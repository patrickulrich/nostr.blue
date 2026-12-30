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

use std::collections::{HashMap, VecDeque};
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
    0, 3, 4, 5, 13, 14, 62, 443, 444, 445, 1059, 7374, 7375, 7376, 9321, 9322, 9323, 10000, 10001,
    10002, 10003, 10004, 10005, 10006, 10007, 10009, 10013, 10019, 10022, 10026, 10050, 10051,
    10063, 10086, 10087, 10088, 10089, 13194, 15128, 15129, 17375, 21001, 21002, 21003, 22242,
    23194, 24133, 24242, 27235, 30000, 30001, 30002, 30003, 30078, 30443, 34128, 35128, 35129,
    38383,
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

/// Maximum number of concurrent queued consent prompts waiting behind the active prompt.
const MAX_QUEUED_CONSENTS: usize = 32;

struct QueuedConsent {
    request: PendingConsentRequest,
    tx: oneshot::Sender<ConsentDecision>,
}

#[derive(Default)]
struct ConsentQueueState {
    active: Option<QueuedConsent>,
    queue: VecDeque<QueuedConsent>,
}

static CONSENT_QUEUE: LazyLock<Mutex<ConsentQueueState>> =
    LazyLock::new(|| Mutex::new(ConsentQueueState::default()));

/// Per-site exponential deny cooldown: `site_key -> (consecutive_denials, blocked_until_secs)`.
static DENY_COOLDOWNS: LazyLock<Mutex<HashMap<String, (u32, u64)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn sync_active_consent_signal(next: Option<PendingConsentRequest>) {
    if dioxus::core::Runtime::try_current().is_some() {
        *PENDING_NSITE_CONSENT.write() = next;
    }
}

/// Clear all pending consent prompts and cooldowns on logout.
pub fn reset_broker_state() {
    let mut denied = Vec::new();
    if let Ok(mut state) = CONSENT_QUEUE.lock() {
        if let Some(active) = state.active.take() {
            denied.push(active.tx);
        }
        for item in state.queue.drain(..) {
            denied.push(item.tx);
        }
    }
    sync_active_consent_signal(None);
    for tx in denied {
        let _ = tx.send(ConsentDecision::Deny);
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
    let mut denied = Vec::new();
    let mut next_display: Option<Option<PendingConsentRequest>> = None;
    if let Ok(mut state) = CONSENT_QUEUE.lock() {
        let mut remaining = VecDeque::with_capacity(state.queue.len());
        for item in state.queue.drain(..) {
            if item.request.site_key == site_key {
                denied.push(item.tx);
            } else {
                remaining.push_back(item);
            }
        }
        state.queue = remaining;

        if state
            .active
            .as_ref()
            .is_some_and(|a| a.request.site_key == site_key)
        {
            if let Some(active) = state.active.take() {
                denied.push(active.tx);
            }
            state.active = state.queue.pop_front();
            next_display = Some(state.active.as_ref().map(|q| q.request.clone()));
        }
    }
    if let Some(display) = next_display {
        sync_active_consent_signal(display);
    }
    for tx in denied {
        let _ = tx.send(ConsentDecision::Deny);
    }
}

/// Resolve the currently displayed (or queued) consent prompt with the user's decision
/// and promote the next queued consent prompt in FIFO order.
pub fn respond_to_consent(request_id: &str, decision: ConsentDecision) {
    let mut resolved_tx: Option<oneshot::Sender<ConsentDecision>> = None;
    let mut next_display: Option<Option<PendingConsentRequest>> = None;

    if let Ok(mut state) = CONSENT_QUEUE.lock() {
        if state
            .active
            .as_ref()
            .is_some_and(|a| a.request.request_id == request_id)
        {
            if let Some(active) = state.active.take() {
                resolved_tx = Some(active.tx);
            }
            state.active = state.queue.pop_front();
            next_display = Some(state.active.as_ref().map(|q| q.request.clone()));
        } else if let Some(pos) = state
            .queue
            .iter()
            .position(|q| q.request.request_id == request_id)
            && let Some(item) = state.queue.remove(pos)
        {
            resolved_tx = Some(item.tx);
        }
    }

    if let Some(display) = next_display {
        sync_active_consent_signal(display);
    }
    if let Some(tx) = resolved_tx {
        let _ = tx.send(decision);
    }
}

/// Remove a single waiter if its caller future is cancelled/dropped before resolution.
fn cancel_consent_request(request_id: &str) {
    let mut next_display: Option<Option<PendingConsentRequest>> = None;
    if let Ok(mut state) = CONSENT_QUEUE.lock() {
        if state
            .active
            .as_ref()
            .is_some_and(|a| a.request.request_id == request_id)
        {
            state.active = state.queue.pop_front();
            next_display = Some(state.active.as_ref().map(|q| q.request.clone()));
        } else if let Some(pos) = state
            .queue
            .iter()
            .position(|q| q.request.request_id == request_id)
        {
            let _ = state.queue.remove(pos);
        }
    }
    if let Some(display) = next_display {
        sync_active_consent_signal(display);
    }
}

struct ConsentCancelGuard {
    request_id: Option<String>,
}

impl Drop for ConsentCancelGuard {
    fn drop(&mut self) {
        if let Some(id) = self.request_id.take() {
            cancel_consent_request(&id);
        }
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

fn enqueue_consent_prompt(prompt: PendingConsentRequest) -> Option<oneshot::Receiver<ConsentDecision>> {
    let (tx, rx) = oneshot::channel();
    let mut to_display: Option<PendingConsentRequest> = None;
    let mut accepted = false;

    if let Ok(mut state) = CONSENT_QUEUE.lock() {
        if state.active.is_none() {
            to_display = Some(prompt.clone());
            state.active = Some(QueuedConsent {
                request: prompt,
                tx,
            });
            accepted = true;
        } else if state.queue.len() < MAX_QUEUED_CONSENTS {
            state.queue.push_back(QueuedConsent {
                request: prompt,
                tx,
            });
            accepted = true;
        } else {
            let _ = tx.send(ConsentDecision::Deny);
        }
    }

    if let Some(display) = to_display {
        sync_active_consent_signal(Some(display));
    }
    accepted.then_some(rx)
}

async fn request_user_consent(prompt: PendingConsentRequest) -> ConsentDecision {
    let id = prompt.request_id.clone();
    let Some(rx) = enqueue_consent_prompt(prompt) else {
        return ConsentDecision::Deny;
    };
    let mut guard = ConsentCancelGuard {
        request_id: Some(id),
    };
    let decision = match rx.await {
        Ok(decision) => decision,
        Err(_) => ConsentDecision::Deny,
    };
    guard.request_id = None;
    decision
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
            #[cfg(all(feature = "spark", feature = "cashu"))]
            const NO_RAIL_READY_ERR: &str = "No instant wallet rail ready — configure Spark, Cashu, NWC, or WebLN in /settings/payments";
            #[cfg(all(feature = "spark", not(feature = "cashu")))]
            const NO_RAIL_READY_ERR: &str = "No instant wallet rail ready — configure Spark, NWC, or WebLN in /settings/payments";
            #[cfg(all(not(feature = "spark"), feature = "cashu"))]
            const NO_RAIL_READY_ERR: &str = "No instant wallet rail ready — configure Cashu, NWC, or WebLN in /settings/payments";
            #[cfg(all(not(feature = "spark"), not(feature = "cashu")))]
            const NO_RAIL_READY_ERR: &str = "No instant wallet rail ready — configure a wallet connection (NWC or WebLN) in /settings/payments";
            let ready = rails
                .iter()
                .find(|r| {
                    r.readiness.is_ready()
                        && r.rail_id != nostrblue_protocol::wallet_keys::rail_ids::EXTERNAL_QR
                })
                .ok_or(NO_RAIL_READY_ERR)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_prompt(id: &str, site: &str) -> PendingConsentRequest {
        PendingConsentRequest {
            request_id: id.to_string(),
            site_key: site.to_string(),
            site_title: format!("Site {site}"),
            method: "getPublicKey".to_string(),
            event_kind: None,
            summary: "Read pubkey".to_string(),
            preview_json: None,
            is_high_risk: false,
            is_payment: false,
            payment_invoice: None,
            payment_amount_sats: None,
        }
    }

    fn active_request_id() -> Option<String> {
        CONSENT_QUEUE
            .lock()
            .unwrap()
            .active
            .as_ref()
            .map(|a| a.request.request_id.clone())
    }

    #[test]
    fn consent_queue_preserves_fifo_order_and_handles_cancellation_and_reset() {
        reset_broker_state();

        // 1. Concurrent prompts queue FIFO without clobbering the active prompt.
        let mut rx1 = enqueue_consent_prompt(sample_prompt("req-1", "site-a")).unwrap();
        let mut rx2 = enqueue_consent_prompt(sample_prompt("req-2", "site-a")).unwrap();
        let mut rx3 = enqueue_consent_prompt(sample_prompt("req-3", "site-b")).unwrap();
        assert_eq!(active_request_id().as_deref(), Some("req-1"));

        // Resolving req-1 delivers its decision and promotes req-2.
        respond_to_consent("req-1", ConsentDecision::AllowOnce);
        assert_eq!(rx1.try_recv().unwrap(), Some(ConsentDecision::AllowOnce));
        assert_eq!(active_request_id().as_deref(), Some("req-2"));

        // Cancelling site-a denies active req-2 and promotes site-b's req-3.
        cancel_site_consents("site-a");
        assert_eq!(rx2.try_recv().unwrap(), Some(ConsentDecision::Deny));
        assert_eq!(active_request_id().as_deref(), Some("req-3"));

        // Resetting broker denies all remaining active & queued waiters cleanly.
        let mut rx4 = enqueue_consent_prompt(sample_prompt("req-4", "site-c")).unwrap();
        reset_broker_state();
        assert_eq!(rx3.try_recv().unwrap(), Some(ConsentDecision::Deny));
        assert_eq!(rx4.try_recv().unwrap(), Some(ConsentDecision::Deny));
        assert_eq!(active_request_id(), None);

        // 2. Dropping a waiter's cancel guard removes it and promotes the next queued item.
        let _rx5 = enqueue_consent_prompt(sample_prompt("req-5", "site-d")).unwrap();
        let mut rx6 = enqueue_consent_prompt(sample_prompt("req-6", "site-d")).unwrap();
        assert_eq!(active_request_id().as_deref(), Some("req-5"));
        {
            let _guard = ConsentCancelGuard {
                request_id: Some("req-5".to_string()),
            };
        }
        assert_eq!(active_request_id().as_deref(), Some("req-6"));
        respond_to_consent("req-6", ConsentDecision::AllowForSite);
        assert_eq!(rx6.try_recv().unwrap(), Some(ConsentDecision::AllowForSite));
        assert_eq!(active_request_id(), None);
    }

    #[test]
    fn high_risk_kinds_sorted_and_blocks_financial_clink_mostro_private_lists() {
        for pair in HIGH_RISK_KINDS.windows(2) {
            assert!(
                pair[0] < pair[1],
                "HIGH_RISK_KINDS must be strictly sorted and deduplicated: {} >= {}",
                pair[0],
                pair[1]
            );
        }
        let required = [
            9321u16, 9322, 9323, 10086, 10087, 10088, 10089, 13194, 21001, 21002, 21003, 38383,
        ];
        for kind in required {
            assert!(
                HIGH_RISK_KINDS.contains(&kind),
                "HIGH_RISK_KINDS missing kind {kind}"
            );
            assert!(
                !is_already_granted("site-test", "signEvent", Some(kind)),
                "High-risk kind {kind} must never auto-approve"
            );
        }
    }
}
