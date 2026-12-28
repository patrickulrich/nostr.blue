//! 3-Stage Sandboxed Nsite / Napplet Capability Broker (`window.napplet` + `window.nostr`).
//!
//! - **Stage 1**: Auto-approves already-granted `(site_key, method, kind)` capabilities
//!   stored in `NSITE_PREFS` (NEVER auto-approves `pay` / value transfers or high-risk
//!   account-takeover event kinds!).
//! - **Stage 2**: Prompts user via `PENDING_NSITE_CONSENT` modal (`Allow Once`,
//!   `Allow for Site`, or `Deny`) with exponential cooldown (`2s -> 4s -> 8s -> 16s -> 30s`)
//!   after denials/cancellations to prevent spam loops.
//! - **Stage 3**: Executes approved requests through unified `BlueSigner`
//!   (`nostr_client::get_signer()`) or `WalletPaymentCoordinator` (`playstore`-safe).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};

use dioxus::prelude::*;
use futures::channel::oneshot;
use nostr_sdk::prelude::{FromBech32, Kind, PublicKey, Tag, Timestamp, UnsignedEvent};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::stores::nsite::pinned::{get_site_permission, grant_site_permission};
use crate::stores::{auth_store, nostr_client, relay};

/// High-risk Nostr event kinds that can overwrite a user's identity, follows,
/// relay routing, Blossom servers, DM/auth/payment payloads, nsite manifests,
/// or encrypted app prefs — never auto-approved!
const HIGH_RISK_KINDS: &[u16] = &[
    0, 3, 4, 5, 13, 14, 62, 443, 444, 445, 1059, 7374, 7375, 7376, 10000, 10001, 10002, 10003,
    10004, 10005, 10006, 10007, 10009, 10013, 10019, 10022, 10026, 10050, 10051, 10063, 15128,
    15129, 17375, 22242, 23194, 24133, 24242, 27235, 30000, 30001, 30002, 30003, 30078, 30443,
    34128, 35128, 35129,
];

static NEXT_CONSENT_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_host_consent_id() -> String {
    let seq = NEXT_CONSENT_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("nsite-consent-{seq}")
}

/// Incoming RPC message received from `public/nsite-host-bridge.js`.
#[derive(Clone, Debug, Deserialize)]
pub struct BridgeInboundMessage {
    pub kind: String,
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

/// Outgoing RPC response sent back to `public/nsite-host-bridge.js`.
#[derive(Clone, Debug, Serialize)]
pub struct BridgeOutboundMessage {
    pub kind: &'static str,
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// User decision returned from `NsiteConsentModal`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConsentDecision {
    AllowOnce,
    AllowForSite,
    Deny,
}

/// Interactive capability prompt rendered by `NsiteConsentModal`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingConsentRequest {
    pub request_id: String,
    pub site_key: String,
    pub site_title: String,
    pub method: String,
    pub event_kind: Option<u16>,
    pub summary: String,
    pub preview_json: Option<String>,
    pub is_high_risk: bool,
    pub is_payment: bool,
    pub payment_invoice: Option<String>,
    pub payment_amount_sats: Option<u64>,
}

/// Active consent prompt displayed in the app shell (cleared on logout).
pub static PENDING_NSITE_CONSENT: GlobalSignal<Option<PendingConsentRequest>> =
    Signal::global(|| None);

type ConsentWaiterMap = HashMap<String, (String, oneshot::Sender<ConsentDecision>)>;

static CONSENT_WAITERS: LazyLock<Mutex<ConsentWaiterMap>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Per-site exponential deny cooldown: `site_key -> (consecutive_denials, blocked_until_secs)`.
static DENY_COOLDOWNS: LazyLock<Mutex<HashMap<String, (u32, u64)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Clear all pending consent prompts and cooldowns on logout.
pub fn reset_broker_state() {
    *PENDING_NSITE_CONSENT.write() = None;
    if let Ok(mut waiters) = CONSENT_WAITERS.lock() {
        for (_, (_, tx)) in waiters.drain() {
            let _ = tx.send(ConsentDecision::Deny);
        }
    }
    if let Ok(mut cd) = DENY_COOLDOWNS.lock() {
        cd.clear();
    }
}

/// Cancel and deny any pending consent prompts originating from `site_key`
/// (e.g. when the user navigates away from or reloads the sandboxed site).
pub fn cancel_site_consents(site_key: &str) {
    if site_key.is_empty() {
        return;
    }
    if dioxus::core::Runtime::try_current().is_some() {
        let should_clear = PENDING_NSITE_CONSENT
            .peek()
            .as_ref()
            .is_some_and(|p| p.site_key == site_key);
        if should_clear {
            *PENDING_NSITE_CONSENT.write() = None;
        }
    }
    if let Ok(mut waiters) = CONSENT_WAITERS.lock() {
        let ids: Vec<String> = waiters
            .iter()
            .filter(|(_, (sk, _))| sk == site_key)
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            if let Some((_, tx)) = waiters.remove(&id) {
                let _ = tx.send(ConsentDecision::Deny);
            }
        }
    }
}

/// Resolve the currently displayed consent modal with the user's decision.
pub fn respond_to_consent(request_id: &str, decision: ConsentDecision) {
    let should_clear = PENDING_NSITE_CONSENT
        .peek()
        .as_ref()
        .is_some_and(|p| p.request_id == request_id);
    if should_clear {
        *PENDING_NSITE_CONSENT.write() = None;
    }
    if let Ok(mut waiters) = CONSENT_WAITERS.lock()
        && let Some((_, tx)) = waiters.remove(request_id)
    {
        let _ = tx.send(decision);
    }
}

fn check_cooldown(site_key: &str) -> Result<(), String> {
    let now = crate::platform::timestamp::now_secs();
    if let Ok(cd) = DENY_COOLDOWNS.lock()
        && let Some(&(_, until)) = cd.get(site_key)
        && now < until
    {
        return Err(format!(
            "Permission request rate-limited for {}s after previous denial",
            until - now
        ));
    }
    Ok(())
}

fn record_denial(site_key: &str) {
    let now = crate::platform::timestamp::now_secs();
    if let Ok(mut cd) = DENY_COOLDOWNS.lock() {
        let (count, _) = cd.get(site_key).copied().unwrap_or((0, 0));
        let next_count = count.saturating_add(1);
        let backoff_secs = (2u64 << next_count.saturating_sub(1).min(4)).min(30);
        cd.insert(site_key.to_string(), (next_count, now + backoff_secs));
    }
}

fn clear_denial(site_key: &str) {
    if let Ok(mut cd) = DENY_COOLDOWNS.lock() {
        cd.remove(site_key);
    }
}

fn is_already_granted(site_key: &str, method: &str, event_kind: Option<u16>) -> bool {
    // Payments, NIP-44 encrypt/decrypt, and high-risk kinds NEVER auto-approve.
    if method == "pay"
        || method == "value"
        || method == "nip44.decrypt"
        || method == "nip44.encrypt"
    {
        return false;
    }
    if method == "signEvent"
        && let Some(k) = event_kind
        && HIGH_RISK_KINDS.contains(&k)
    {
        return false;
    }
    let Some(grant) = get_site_permission(site_key) else {
        return false;
    };
    if method == "signEvent" {
        if let Some(k) = event_kind {
            return grant.allowed_kinds.contains(&k)
                || grant.allowed_methods.iter().any(|m| m == "signEvent");
        }
        return grant.allowed_methods.iter().any(|m| m == "signEvent");
    }
    grant.allowed_methods.iter().any(|m| m == method)
}

async fn request_user_consent(prompt: PendingConsentRequest) -> ConsentDecision {
    let id = prompt.request_id.clone();
    let site_key = prompt.site_key.clone();
    let (tx, rx) = oneshot::channel();
    if let Ok(mut waiters) = CONSENT_WAITERS.lock() {
        waiters.insert(id.clone(), (site_key, tx));
    }
    *PENDING_NSITE_CONSENT.write() = Some(prompt);
    match rx.await {
        Ok(decision) => decision,
        Err(_) => ConsentDecision::Deny,
    }
}

/// Handle a single RPC request from a sandboxed nsite/napplet.
pub async fn handle_rpc_request(
    site_key: &str,
    site_title: &str,
    req: BridgeInboundMessage,
) -> BridgeOutboundMessage {
    let req_id = req.id.clone();
    match dispatch_rpc(site_key, site_title, &req.id, &req.method, &req.params).await {
        Ok(result) => BridgeOutboundMessage {
            kind: "rpc_response",
            id: req_id,
            result: Some(result),
            error: None,
        },
        Err(err) => BridgeOutboundMessage {
            kind: "rpc_response",
            id: req_id,
            result: None,
            error: Some(err),
        },
    }
}

async fn dispatch_rpc(
    site_key: &str,
    site_title: &str,
    req_id: &str,
    method: &str,
    params: &Value,
) -> Result<Value, String> {
    // Hard reject deprecated NIP-04.
    if method.starts_with("nip04") {
        return Err("NIP-04 is deprecated and disabled for sandboxed apps; use NIP-44".to_string());
    }

    if !auth_store::is_authenticated() {
        return Err("Sign in to nostr.blue to use Nostr capabilities".to_string());
    }

    check_cooldown(site_key)?;

    match method {
        "getPublicKey" => {
            ensure_consent(
                site_key,
                site_title,
                req_id,
                method,
                None,
                "Read your Nostr public key (npub/hex)".to_string(),
                None,
                false,
            )
            .await?;
            let pk = auth_store::get_pubkey().ok_or("No active public key")?;
            let parsed = PublicKey::from_bech32(&pk)
                .or_else(|_| PublicKey::from_hex(&pk))
                .map_err(|e| format!("Invalid pubkey: {e}"))?;
            Ok(Value::String(parsed.to_hex()))
        }
        "getRelays" => {
            ensure_consent(
                site_key,
                site_title,
                req_id,
                method,
                None,
                "Read your configured NIP-65 relay list".to_string(),
                None,
                false,
            )
            .await?;
            let mut map = serde_json::Map::new();
            if let Some(meta) = relay::USER_RELAY_METADATA.peek().as_ref() {
                for r in &meta.relays {
                    map.insert(
                        r.url.clone(),
                        serde_json::json!({ "read": r.read, "write": r.write }),
                    );
                }
            }
            Ok(Value::Object(map))
        }
        "signEvent" => {
            let ev_obj = params
                .get("event")
                .ok_or("Missing 'event' parameter")?;
            let kind_u16 = ev_obj
                .get("kind")
                .and_then(|v| v.as_u64())
                .and_then(|k| u16::try_from(k).ok())
                .ok_or("Invalid or missing event 'kind'")?;
            let content = ev_obj
                .get("content")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let is_high_risk = HIGH_RISK_KINDS.contains(&kind_u16);
            let preview = serde_json::to_string_pretty(ev_obj).ok();
            let summary = if is_high_risk {
                format!("Sign sensitive kind {kind_u16} event (modifies core account state)")
            } else {
                format!("Sign Nostr kind {kind_u16} event")
            };

            ensure_consent(
                site_key,
                site_title,
                req_id,
                method,
                Some(kind_u16),
                summary,
                preview,
                is_high_risk,
            )
            .await?;

            let signer = nostr_client::get_signer()
                .ok_or("No active signer")?
                .as_nostr_signer();
            let mut tags = Vec::new();
            if let Some(raw_tags) = ev_obj.get("tags").and_then(|v| v.as_array()) {
                for t in raw_tags {
                    if let Some(arr) = t.as_array() {
                        let fields: Vec<String> = arr
                            .iter()
                            .filter_map(|x| x.as_str().map(ToString::to_string))
                            .collect();
                        if !fields.is_empty()
                            && let Ok(parsed_tag) = Tag::parse(fields)
                        {
                            tags.push(parsed_tag);
                        }
                    }
                }
            }
            let created_at = ev_obj
                .get("created_at")
                .and_then(|v| v.as_u64())
                .unwrap_or_else(crate::platform::timestamp::now_secs);
            let pk = signer
                .get_public_key()
                .await
                .map_err(|e| format!("Signer pubkey failed: {e}"))?;
            let unsigned = UnsignedEvent::new(
                pk,
                Timestamp::from(created_at),
                Kind::from(kind_u16),
                tags,
                content,
            );
            let signed = signer
                .sign_event(unsigned)
                .await
                .map_err(|e| format!("Signing failed: {e}"))?;
            serde_json::to_value(&signed).map_err(|e| format!("Serialization failed: {e}"))
        }
        "nip44.encrypt" => {
            let peer_hex = params
                .get("pubkey")
                .and_then(|v| v.as_str())
                .ok_or("Missing 'pubkey'")?;
            let plaintext = params
                .get("plaintext")
                .and_then(|v| v.as_str())
                .ok_or("Missing 'plaintext'")?;
            let peer = PublicKey::from_hex(peer_hex)
                .or_else(|_| PublicKey::from_bech32(peer_hex))
                .map_err(|e| format!("Invalid peer pubkey: {e}"))?;

            // Block self-encryption (prevents sandboxed apps from using the host signer as a
            // NIP-44 encryption oracle targeting the user's own account pubkey).
            let own_pk = auth_store::get_pubkey()
                .and_then(|pk| PublicKey::from_bech32(&pk).or_else(|_| PublicKey::from_hex(&pk)).ok())
                .ok_or("No active public key")?;
            if peer == own_pk {
                return Err(
                    "Sandboxed apps cannot NIP-44 encrypt to your own account pubkey".to_string(),
                );
            }

            ensure_consent(
                site_key,
                site_title,
                req_id,
                method,
                None,
                format!(
                    "Encrypt private message (NIP-44) for {}…",
                    &peer.to_hex()[..8]
                ),
                None,
                true,
            )
            .await?;

            let signer = nostr_client::get_signer()
                .ok_or("No active signer")?
                .as_nostr_signer();
            let ct = signer
                .nip44_encrypt(&peer, plaintext)
                .await
                .map_err(|e| format!("NIP-44 encrypt failed: {e}"))?;
            Ok(Value::String(ct))
        }
        "nip44.decrypt" => {
            let peer_hex = params
                .get("pubkey")
                .and_then(|v| v.as_str())
                .ok_or("Missing 'pubkey'")?;
            let ciphertext = params
                .get("ciphertext")
                .and_then(|v| v.as_str())
                .ok_or("Missing 'ciphertext'")?;
            let peer = PublicKey::from_hex(peer_hex)
                .or_else(|_| PublicKey::from_bech32(peer_hex))
                .map_err(|e| format!("Invalid peer pubkey: {e}"))?;

            // Never allow sandboxed sites/napplets to decrypt self-encrypted account
            // blobs (NIP-78 prefs, funding keys, Cashu tokens, AI keys, Trip Passports).
            let own_pk = auth_store::get_pubkey()
                .and_then(|pk| PublicKey::from_bech32(&pk).or_else(|_| PublicKey::from_hex(&pk)).ok())
                .ok_or("No active public key")?;
            if peer == own_pk {
                return Err(
                    "Sandboxed apps cannot decrypt self-encrypted account data (NIP-44 to your own pubkey)"
                        .to_string(),
                );
            }

            ensure_consent(
                site_key,
                site_title,
                req_id,
                method,
                None,
                format!(
                    "Decrypt private message (NIP-44) from {}…",
                    &peer.to_hex()[..8]
                ),
                None,
                true,
            )
            .await?;

            let signer = nostr_client::get_signer()
                .ok_or("No active signer")?
                .as_nostr_signer();
            let signer_pk = signer
                .get_public_key()
                .await
                .map_err(|e| format!("Signer pubkey failed: {e}"))?;
            if peer == signer_pk {
                return Err(
                    "Sandboxed apps cannot decrypt self-encrypted account data (NIP-44 to your own pubkey)"
                        .to_string(),
                );
            }
            let pt = signer
                .nip44_decrypt(&peer, ciphertext)
                .await
                .map_err(|e| format!("NIP-44 decrypt failed: {e}"))?;
            Ok(Value::String(pt))
        }
        "pay" | "value" => {
            let invoice = params
                .get("invoice")
                .or_else(|| params.get("bolt11"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or("Missing BOLT11 'invoice' for payment request")?
                .to_string();
            let parsed = crate::stores::media::blossom_payment::parse_lightning_request(&invoice)
                .map_err(|e| format!("Invalid BOLT11 invoice: {e}"))?;

            // Stage 2: ALWAYS prompt per transaction (never auto-approved).
            let decision = request_user_consent(PendingConsentRequest {
                request_id: next_host_consent_id(),
                site_key: site_key.to_string(),
                site_title: site_title.to_string(),
                method: "pay".to_string(),
                event_kind: None,
                summary: format!("Pay {} sats Lightning invoice", parsed.amount_sats),
                preview_json: Some(invoice.clone()),
                is_high_risk: true,
                is_payment: true,
                payment_invoice: Some(invoice.clone()),
                payment_amount_sats: Some(parsed.amount_sats),
            })
            .await;
            if decision == ConsentDecision::Deny {
                record_denial(site_key);
                return Err("Payment declined by user".to_string());
            }
            clear_denial(site_key);

            // Stage 3: Execute via unified WalletPaymentCoordinator (`playstore`-safe).
            let target = crate::services::payments::coordinator::PaymentTarget {
                amount_sats: parsed.amount_sats,
                bolt11: Some(invoice),
                ..Default::default()
            };
            let rails = crate::services::payments::coordinator::evaluate_available_rails(&target);
            let ready = rails
                .iter()
                .find(|r| {
                    r.readiness.is_ready()
                        && r.rail_id != nostrblue_protocol::wallet_keys::rail_ids::EXTERNAL_QR
                })
                .ok_or(if cfg!(feature = "spark") {
                    "No instant wallet rail ready — configure Spark, Cashu, NWC, or WebLN in /settings/payments"
                } else {
                    "No instant wallet rail ready — configure Cashu, NWC, or WebLN in /settings/payments"
                })?;
            match crate::services::payments::coordinator::pay_via_rail(
                &ready.rail_id,
                &target,
                ready.selected_mint.as_deref(),
            )
            .await
            {
                crate::services::payments::coordinator::CoordinatorPayOutcome::Paid {
                    proof,
                    ..
                } => Ok(serde_json::json!({ "preimage": proof, "paid": true })),
                crate::services::payments::coordinator::CoordinatorPayOutcome::Ambiguous {
                    reason,
                    ..
                } => Err(format!("Payment status ambiguous (not retried): {reason}")),
                crate::services::payments::coordinator::CoordinatorPayOutcome::Failed {
                    reason,
                    ..
                } => Err(reason),
            }
        }
        other => Err(format!("Unsupported capability method: {other}")),
    }
}

#[allow(clippy::too_many_arguments)]
async fn ensure_consent(
    site_key: &str,
    site_title: &str,
    _req_id: &str,
    method: &str,
    event_kind: Option<u16>,
    summary: String,
    preview_json: Option<String>,
    is_high_risk: bool,
) -> Result<(), String> {
    if is_already_granted(site_key, method, event_kind) {
        return Ok(());
    }
    let decision = request_user_consent(PendingConsentRequest {
        request_id: next_host_consent_id(),
        site_key: site_key.to_string(),
        site_title: site_title.to_string(),
        method: method.to_string(),
        event_kind,
        summary,
        preview_json,
        is_high_risk,
        is_payment: false,
        payment_invoice: None,
        payment_amount_sats: None,
    })
    .await;

    match decision {
        ConsentDecision::Deny => {
            record_denial(site_key);
            Err("Permission denied by user".to_string())
        }
        ConsentDecision::AllowOnce => {
            clear_denial(site_key);
            Ok(())
        }
        ConsentDecision::AllowForSite => {
            clear_denial(site_key);
            if !is_high_risk {
                grant_site_permission(site_key, site_title, method, event_kind).await;
            }
            Ok(())
        }
    }
}
