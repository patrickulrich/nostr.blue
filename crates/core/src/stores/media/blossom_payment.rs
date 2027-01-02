//! BUD-07 payment handling: 402 `Payment Required` flows for Blossom
//! uploads/downloads (X-Lightning / X-Cashu).
//!
//! Architecture: when a preflight or request surfaces a payment challenge,
//! the failing task publishes a [`PaymentPrompt`] on a global signal and
//! *awaits* a matching [`BlossomPaymentProof`] (submitted by the payment
//! modal once the user pays), then transparently retries with the proof.
//! This keeps every existing upload/download call site unchanged.

use std::collections::{HashSet, VecDeque};

use dioxus::prelude::*;
use nostr_blossom::client::{BlossomPaymentProof, BlossomPaymentRequest};

use crate::stores::media::blossom_uri::sanitize_server_text;

/// Hard cap on automatic payments — refused before any wallet interaction
/// (a hard-sats rail).
pub const MAX_PAYMENT_SATS: u64 = 10_000;

/// How long a pending operation waits for the user to complete payment
/// before giving up (polls the proof map below).
const PAYMENT_WAIT_SECS: u64 = 300;

/// Which Blossom operation triggered a BUD-07 `402 Payment Required` prompt.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PaymentOperation {
    #[default]
    Upload,
    Media,
    Mirror,
    Download,
    Delete,
    List,
}

impl PaymentOperation {
    pub fn verb(self) -> &'static str {
        match self {
            Self::Upload => "upload",
            Self::Media => "optimize media on",
            Self::Mirror => "mirror",
            Self::Download => "download",
            Self::Delete => "delete",
            Self::List => "list files on",
        }
    }

    /// Stable key segment for scoping `ANSWERED_PROMPTS` and proof waiters per operation.
    pub fn key_part(self) -> &'static str {
        match self {
            Self::Upload => "upload",
            Self::Media => "media",
            Self::Mirror => "mirror",
            Self::Download => "download",
            Self::Delete => "delete",
            Self::List => "list",
        }
    }
}

/// Canonical `scheme://host[:port]` origin key preserving non-default ports.
pub fn canonical_origin(url: &nostr::types::Url) -> String {
    let serialized = url.origin().ascii_serialization();
    if serialized != "null" && !serialized.is_empty() {
        return serialized;
    }
    match (url.host_str(), url.port()) {
        (Some(host), Some(port)) => format!("{}://{host}:{port}", url.scheme()),
        (Some(host), None) => format!("{}://{host}", url.scheme()),
        (None, _) => url.as_str().trim_end_matches('/').to_string(),
    }
}

/// A payment challenge surfaced by a Blossom server (402).
#[derive(Clone, Debug, PartialEq)]
pub struct PaymentPrompt {
    /// Server origin the challenge came from (preserving non-default ports).
    pub server: String,
    /// Hash of the blob the payment unlocks (uploads: blob about to be
    /// sent; downloads: blob being fetched; listings: pubkey hex).
    pub sha256: String,
    /// Parsed `X-{method}` payment requests (may be empty on the web when
    /// the server does not expose them cross-origin).
    pub requests: Vec<BlossomPaymentRequest>,
    /// Sanitized `X-Reason`, display only.
    pub reason: Option<String>,
    /// Operation that triggered this 402 challenge.
    pub operation: PaymentOperation,
    /// Optional per-request discriminator (e.g. BUD-12 pagination cursor for
    /// `PaymentOperation::List`) so distinct pages never collide in
    /// `ANSWERED_PROMPTS` or `BLOSSOM_PAYMENT_PROOFS`.
    pub cursor: Option<String>,
}

impl PaymentPrompt {
    /// Scoped proof-map and pay-loop key for this `(server, sha256, operation, cursor)` tuple.
    pub fn key(&self) -> String {
        proof_key(
            &self.server,
            &self.sha256,
            self.operation,
            self.cursor.as_deref(),
        )
    }

    /// The lightning `X-Lightning` request, if advertised.
    pub fn lightning_request(&self) -> Option<&BlossomPaymentRequest> {
        self.requests
            .iter()
            .find(|r| r.method.eq_ignore_ascii_case("lightning"))
    }

    /// The cashu `X-Cashu` request, if advertised.
    #[cfg_attr(not(feature = "cashu"), allow(dead_code))]
    pub fn cashu_request(&self) -> Option<&BlossomPaymentRequest> {
        self.requests
            .iter()
            .find(|r| r.method.eq_ignore_ascii_case("cashu"))
    }
}

pub fn proof_key(
    server: &str,
    sha256: &str,
    operation: PaymentOperation,
    cursor: Option<&str>,
) -> String {
    match cursor.map(str::trim).filter(|c| !c.is_empty()) {
        Some(c) => format!("{server}|{sha256}|{}|{c}", operation.key_part()),
        None => format!("{server}|{sha256}|{}", operation.key_part()),
    }
}

/// The active payment challenge (head of [`PROMPT_QUEUE`]), rendered by the
/// app-shell modal. Pending upload/download/mirror/list tasks enqueue prompts
/// in FIFO order and await their per-request `oneshot` channel.
pub static BLOSSOM_PAYMENT_PROMPT: GlobalSignal<Option<PaymentPrompt>> = Signal::global(|| None);

struct PendingPromptEntry {
    key: String,
    prompt: PaymentPrompt,
    waiters: Vec<tokio::sync::oneshot::Sender<Option<BlossomPaymentProof>>>,
    /// Stashed receiver created at `prompt_for_payment` time and claimed by
    /// `wait_for_proof` so existing two-step callers receive a dedicated
    /// per-request `oneshot` channel without race windows.
    pending_rx: Option<tokio::sync::oneshot::Receiver<Option<BlossomPaymentProof>>>,
}

#[derive(Default)]
struct PromptQueueState {
    active: Option<PendingPromptEntry>,
    queued: VecDeque<PendingPromptEntry>,
    /// Settled non-refundable proofs (e.g. Lightning preimages) keyed by
    /// `(canonical_origin, sha256)` across all operations so a single blob
    /// transfer on the same server can NEVER prompt a second time across
    /// `Media` / `Mirror` / `Upload` tiers (`P1-09`).
    settled_non_refundable_blobs: HashSet<(String, String)>,
}

impl PromptQueueState {
    fn head_prompt(&self) -> Option<PaymentPrompt> {
        self.active.as_ref().map(|e| e.prompt.clone())
    }

    #[cfg(any(test, feature = "test-support"))]
    fn is_empty(&self) -> bool {
        self.active.is_none()
            && self.queued.is_empty()
            && self.settled_non_refundable_blobs.is_empty()
    }
}

static PROMPT_QUEUE: std::sync::LazyLock<std::sync::Mutex<PromptQueueState>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(PromptQueueState::default()));

/// Guards against a malicious server looping pay→402→prompt: at most one
/// prompt per `(server, sha256, operation, cursor)` per app session.
static ANSWERED_PROMPTS: GlobalSignal<HashSet<String>> = Signal::global(HashSet::new);

#[cfg(all(test, not(target_arch = "wasm32")))]
static TEST_CASHU_RECLAIMED_COUNT: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) fn test_cashu_reclaimed_count() -> usize {
    TEST_CASHU_RECLAIMED_COUNT.load(std::sync::atomic::Ordering::SeqCst)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) fn reset_test_cashu_reclaimed_count() {
    TEST_CASHU_RECLAIMED_COUNT.store(0, std::sync::atomic::Ordering::SeqCst);
}

fn blob_scope_key(server: &str, sha256: &str) -> (String, String) {
    (
        server.trim().trim_end_matches('/').to_ascii_lowercase(),
        sha256.trim().to_ascii_lowercase(),
    )
}

fn sync_prompt_signal(head: Option<PaymentPrompt>) {
    if dioxus::core::Runtime::try_current().is_some() {
        *BLOSSOM_PAYMENT_PROMPT.write() = head;
    }
}

/// Returns `true` ONLY for bearer Cashu proofs that can be safely reclaimed if
/// the server rejects or fails the paid request; returns `false` for settled
/// non-refundable payments such as Lightning preimages (`P1-09`).
pub fn is_refundable_proof(proof: &BlossomPaymentProof) -> bool {
    proof.method.eq_ignore_ascii_case("cashu") && proof.proof.starts_with("cashuB")
}

/// Whether a non-refundable proof (e.g. Lightning) was already settled for this
/// `(server, sha256)` blob and has not yet completed a 2xx transfer.
pub fn has_settled_non_refundable_payment(server: &str, sha256: &str) -> bool {
    let key = blob_scope_key(server, sha256);
    PROMPT_QUEUE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .settled_non_refundable_blobs
        .contains(&key)
}

/// Currently active (head) payment prompt in the FIFO coordinator (runtime-free).
pub fn active_prompt_snapshot() -> Option<PaymentPrompt> {
    PROMPT_QUEUE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .head_prompt()
}

fn spawn_cashu_reclaim(proof: BlossomPaymentProof) {
    if !is_refundable_proof(&proof) {
        return;
    }
    if dioxus::core::Runtime::try_current().is_some() {
        crate::platform::spawn::spawn_forever_catch_unwind("blossom_cashu_reclaim", async move {
            reclaim_unspent_cashu_proof(&proof).await;
        });
    } else {
        #[cfg(all(test, not(target_arch = "wasm32")))]
        TEST_CASHU_RECLAIMED_COUNT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Best-effort reclaim of an unspent bearer Cashu token after an upload,
/// download, or payment-wait failure. Safe even if the server already redeemed
/// the token (`TokenAlreadySpent` is ignored harmlessly).
#[cfg(feature = "cashu")]
pub async fn reclaim_unspent_cashu_proof(proof: &BlossomPaymentProof) {
    if !is_refundable_proof(proof) {
        return;
    }
    #[cfg(all(test, not(target_arch = "wasm32")))]
    TEST_CASHU_RECLAIMED_COUNT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    crate::lifecycle::reclaim_cashu_proof(proof.clone()).await;
}

/// No-op stub when the `cashu` feature is disabled (e.g. `playstore` builds).
#[cfg(not(feature = "cashu"))]
pub async fn reclaim_unspent_cashu_proof(proof: &BlossomPaymentProof) {
    #[cfg(all(test, not(target_arch = "wasm32")))]
    if is_refundable_proof(proof) {
        TEST_CASHU_RECLAIMED_COUNT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
    let _ = proof;
}

/// Enqueue a payment prompt into the FIFO queue (unless this challenge was
/// already answered or a non-refundable Lightning payment already settled for
/// `(server, sha256)` — refusing pay-loops and cross-tier double-pay).
///
/// Concurrent 402 challenges from multiple servers are queued in FIFO order
/// without overwriting the currently displayed [`BLOSSOM_PAYMENT_PROMPT`].
pub fn prompt_for_payment(prompt: PaymentPrompt) -> bool {
    let key = prompt.key();
    if dioxus::core::Runtime::try_current().is_some() && ANSWERED_PROMPTS.peek().contains(&key) {
        log::warn!("Blossom server {key} re-requesting payment after proof; refusing");
        return false;
    }
    let bkey = blob_scope_key(&prompt.server, &prompt.sha256);
    let new_head = {
        let mut state = PROMPT_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        if state.settled_non_refundable_blobs.contains(&bkey) {
            log::warn!(
                "Refusing second payment prompt for {}|{} after settled non-refundable payment",
                prompt.server,
                prompt.sha256
            );
            return false;
        }
        // Coalesce duplicate enqueues of the exact same prompt key without duplicating queue slots.
        if state.active.as_ref().is_some_and(|e| e.key == key)
            || state.queued.iter().any(|e| e.key == key)
        {
            return true;
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        let entry = PendingPromptEntry {
            key,
            prompt: prompt.clone(),
            waiters: vec![tx],
            pending_rx: Some(rx),
        };
        if state.active.is_none() {
            state.active = Some(entry);
            Some(state.head_prompt())
        } else {
            state.queued.push_back(entry);
            None
        }
    };
    if let Some(head) = new_head {
        sync_prompt_signal(head);
    }
    true
}

/// Called by the payment modal after a successful payment. Resolves ONLY the
/// matching prompt's `oneshot` waiter and promotes the next FIFO-queued prompt
/// to [`BLOSSOM_PAYMENT_PROMPT`]. If the waiter already exited/timed out,
/// immediately reclaims any bearer Cashu proof so ecash is never stranded.
pub fn submit_proof(
    server: &str,
    sha256: &str,
    operation: PaymentOperation,
    cursor: Option<&str>,
    proof: BlossomPaymentProof,
) {
    let key = proof_key(server, sha256, operation, cursor);
    let bkey = blob_scope_key(server, sha256);
    let non_refundable = !is_refundable_proof(&proof);

    let (removed_entry, next_head) = {
        let mut state = PROMPT_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        if non_refundable {
            state.settled_non_refundable_blobs.insert(bkey);
        }
        if state.active.as_ref().is_some_and(|e| e.key == key) {
            let entry = state.active.take();
            state.active = state.queued.pop_front();
            (entry, Some(state.head_prompt()))
        } else if let Some(pos) = state.queued.iter().position(|e| e.key == key) {
            (state.queued.remove(pos), None)
        } else {
            (None, None)
        }
    };

    if let Some(head) = next_head {
        sync_prompt_signal(head);
    }

    let Some(entry) = removed_entry else {
        log::warn!(
            "Blossom payment proof submitted after waiter exited ({key}); attempting Cashu reclaim"
        );
        spawn_cashu_reclaim(proof);
        return;
    };

    // Deliver the single-use proof to the first live waiter. If every waiter
    // already closed (dropped/timed out), reclaim bearer Cashu immediately.
    let mut undelivered = Some(proof);
    let mut delivered = false;
    for tx in entry.waiters {
        if let Some(p) = undelivered.take() {
            match tx.send(Some(p)) {
                Ok(()) => delivered = true,
                Err(Some(returned)) => undelivered = Some(returned),
                Err(None) => {}
            }
        } else {
            let _ = tx.send(None);
        }
    }

    if delivered {
        if dioxus::core::Runtime::try_current().is_some() {
            ANSWERED_PROMPTS.write().insert(key);
        }
    } else if let Some(stranded) = undelivered {
        log::warn!(
            "Blossom payment waiter closed before receiving proof ({key}); attempting Cashu reclaim"
        );
        spawn_cashu_reclaim(stranded);
    }
}

/// Clear a completed paid operation from `ANSWERED_PROMPTS` and the
/// non-refundable settlement guard once the server accepts the proof with a
/// 2xx response so subsequent legitimate operations on the same blob work.
pub fn clear_answered_prompt(
    server: &str,
    sha256: &str,
    operation: PaymentOperation,
    cursor: Option<&str>,
) {
    let key = proof_key(server, sha256, operation, cursor);
    let bkey = blob_scope_key(server, sha256);
    PROMPT_QUEUE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .settled_non_refundable_blobs
        .remove(&bkey);
    if dioxus::core::Runtime::try_current().is_some() {
        ANSWERED_PROMPTS.write().remove(&key);
    }
}

/// Dismiss ONLY the currently displayed head prompt without paying, and
/// promote the next queued prompt (if any) instead of cancelling competing
/// requests.
pub fn dismiss_prompt() {
    let (dismissed, next_head) = {
        let mut state = PROMPT_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        let dismissed = state.active.take();
        state.active = state.queued.pop_front();
        (dismissed, state.head_prompt())
    };
    if let Some(entry) = dismissed {
        for tx in entry.waiters {
            let _ = tx.send(None);
        }
    }
    sync_prompt_signal(next_head);
}

/// Clear all in-memory Blossom BUD-07 payment prompts, queued waiters,
/// settled-payment guards, and session answer records on logout so bearer
/// payment proofs never leak across accounts.
pub fn reset() {
    let drained_waiters: Vec<tokio::sync::oneshot::Sender<Option<BlossomPaymentProof>>> = {
        let mut state = PROMPT_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        let mut waiters = Vec::new();
        if let Some(entry) = state.active.take() {
            waiters.extend(entry.waiters);
        }
        for entry in state.queued.drain(..) {
            waiters.extend(entry.waiters);
        }
        state.settled_non_refundable_blobs.clear();
        waiters
    };
    for tx in drained_waiters {
        let _ = tx.send(None);
    }
    sync_prompt_signal(None);
    if dioxus::core::Runtime::try_current().is_some() {
        ANSWERED_PROMPTS.write().clear();
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod account_reset_test_hooks {
    use super::*;

    pub fn seed() {
        let prompt = PaymentPrompt {
            server: "https://blossom.example".to_string(),
            sha256: "aa".repeat(32),
            requests: Vec::new(),
            reason: None,
            operation: PaymentOperation::Upload,
            cursor: None,
        };
        let _ = prompt_for_payment(prompt);
        PROMPT_QUEUE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .settled_non_refundable_blobs
            .insert(blob_scope_key("https://blossom.example", &"aa".repeat(32)));
        ANSWERED_PROMPTS
            .write()
            .insert("https://blossom.example|seed".to_string());
    }

    pub fn is_cleared() -> bool {
        BLOSSOM_PAYMENT_PROMPT.peek().is_none()
            && PROMPT_QUEUE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
            && ANSWERED_PROMPTS.peek().is_empty()
    }
}

fn take_or_attach_waiter(
    key: &str,
) -> Option<tokio::sync::oneshot::Receiver<Option<BlossomPaymentProof>>> {
    let mut state = PROMPT_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    let entry = if state.active.as_ref().is_some_and(|e| e.key == key) {
        state.active.as_mut()
    } else {
        state.queued.iter_mut().find(|e| e.key == key)
    }?;
    if let Some(rx) = entry.pending_rx.take() {
        return Some(rx);
    }
    let (tx, rx) = tokio::sync::oneshot::channel();
    entry.waiters.push(tx);
    Some(rx)
}

fn prune_entry_without_waiters(
    state: &mut PromptQueueState,
    key: &str,
) -> Option<Option<PaymentPrompt>> {
    if let Some(active) = state.active.as_mut()
        && active.key == key
    {
        active.waiters.retain(|tx| !tx.is_closed());
        if active.waiters.is_empty() && active.pending_rx.is_none() {
            state.active = state.queued.pop_front();
            return Some(state.head_prompt());
        }
        return None;
    }
    for entry in &mut state.queued {
        if entry.key == key {
            entry.waiters.retain(|tx| !tx.is_closed());
        }
    }
    state
        .queued
        .retain(|e| !e.waiters.is_empty() || e.pending_rx.is_some());
    None
}

struct PromptWaiterCleanup {
    key: String,
    rx: Option<tokio::sync::oneshot::Receiver<Option<BlossomPaymentProof>>>,
    completed: bool,
}

impl Drop for PromptWaiterCleanup {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        // Reclaim any bearer Cashu proof that raced right as this waiter was
        // dropped, cancelled, or timed out.
        if let Some(mut rx) = self.rx.take()
            && let Ok(Some(late_proof)) = rx.try_recv()
        {
            spawn_cashu_reclaim(late_proof);
        }
        let next_head = {
            let mut state = PROMPT_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
            prune_entry_without_waiters(&mut state, &self.key)
        };
        if let Some(head) = next_head {
            sync_prompt_signal(head);
        }
    }
}

/// Wait on the prompt's per-request `oneshot` channel up to [`PAYMENT_WAIT_SECS`].
/// Returns the proof on payment, or `None` on dismissal, reset, or timeout.
/// Automatically reclaims bearer Cashu proofs and promotes the next queued
/// prompt if this future is dropped or times out.
pub async fn wait_for_proof(
    server: &str,
    sha256: &str,
    operation: PaymentOperation,
    cursor: Option<&str>,
) -> Option<BlossomPaymentProof> {
    wait_for_proof_with_timeout(
        server,
        sha256,
        operation,
        cursor,
        std::time::Duration::from_secs(PAYMENT_WAIT_SECS),
    )
    .await
}

async fn wait_for_proof_with_timeout(
    server: &str,
    sha256: &str,
    operation: PaymentOperation,
    cursor: Option<&str>,
    timeout: std::time::Duration,
) -> Option<BlossomPaymentProof> {
    let key = proof_key(server, sha256, operation, cursor);
    let rx = take_or_attach_waiter(&key)?;
    let mut cleanup = PromptWaiterCleanup {
        key,
        rx: Some(rx),
        completed: false,
    };
    {
        use futures::FutureExt;
        let rx_ref = cleanup.rx.as_mut().expect("oneshot receiver present");
        let wait = rx_ref.fuse();
        let timer = crate::platform::timer::sleep(timeout).fuse();
        futures::pin_mut!(wait, timer);
        futures::select! {
            res = wait => match res {
                Ok(proof_opt) => {
                    cleanup.completed = true;
                    proof_opt
                }
                Err(_) => {
                    cleanup.completed = true;
                    None
                }
            },
            _ = timer => None,
        }
    }
}

/// Derived, verified details of a lightning payment challenge. Amountless
/// invoices are refused outright (they cannot be shown to the user safely).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LightningDetails {
    pub invoice: String,
    /// Re-derived from the BOLT11 string itself, never from UI state.
    pub amount_sats: u64,
    pub memo: String,
}

fn strip_optional_header_quotes(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        trimmed[1..trimmed.len() - 1].trim()
    } else {
        trimmed
    }
}

/// Parse an `X-Lightning` BOLT11 request, re-deriving the amount from the
/// invoice (never trust a displayed amount — the invoice is what gets paid).
/// Refuses amountless invoices and amounts above [`MAX_PAYMENT_SATS`].
pub fn parse_lightning_request(request: &str) -> Result<LightningDetails, String> {
    let invoice = strip_optional_header_quotes(request);
    // Validate signature, Bitcoin mainnet currency, and WASM-safe expiry
    // (with 60s safety margin) via the shared BOLT11 validator.
    let inv = crate::utils::bolt11::validate_invoice(
        invoice,
        crate::utils::bolt11::InvoiceExpectation::default(),
    )?;
    let msats = inv
        .amount_milli_satoshis()
        .ok_or_else(|| "Amountless invoices are not supported".to_string())?;
    let amount_sats = msats.div_ceil(1000);
    if amount_sats == 0 {
        return Err("Invoice amount is zero".to_string());
    }
    if amount_sats > MAX_PAYMENT_SATS {
        return Err(format!(
            "Payment of {amount_sats} sats exceeds the {MAX_PAYMENT_SATS} sat safety cap"
        ));
    }
    Ok(LightningDetails {
        invoice: invoice.to_string(),
        amount_sats,
        memo: sanitize_server_text(&inv.description().to_string()),
    })
}

/// Decoded NUT-24 `creqA` / NUT-26 `creqb1` cashu payment request.
/// (Outside the `cashu` feature there is no payer, so this is decode-only.)
#[cfg_attr(not(feature = "cashu"), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CashuDetails {
    /// Requested amount in the request unit (payments only supported in sat).
    pub amount: u64,
    pub unit: String,
    /// Mints the server accepts tokens from.
    pub mints: Vec<String>,
    pub description: Option<String>,
    /// Validated NUT-10 locking condition (e.g. P2PK), preserved so the payer
    /// never silently sends unlocked bearer ecash when a lock was requested.
    pub nut10: Option<nostrblue_protocol::nips::cashu_req::CashuNut10SecretRequest>,
}

/// Decode a NUT-24 cashu payment request (`creqA…` CBOR+base64 or NUT-26
/// `creqb1…` bech32m TLV — both formats are NUT-24 MUSTs) via our pure-Rust
/// `nostrblue_protocol::nips::cashu_req` decoder.
/// Only sat-denominated requests with an explicit unit, positive amount, and a
/// mint list are payable by this client.
#[cfg(feature = "cashu")]
pub fn decode_cashu_request(request: &str) -> Result<CashuDetails, String> {
    use nostrblue_protocol::nips::cashu_req::CashuPaymentRequest;
    use std::str::FromStr;

    let normalized = strip_optional_header_quotes(request);
    let parsed = CashuPaymentRequest::from_str(normalized)
        .map_err(|e| format!("Invalid cashu payment request: {e}"))?;
    let explicit_unit = parsed
        .unit
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .map(str::to_ascii_lowercase);
    let unit = match explicit_unit {
        Some(u) => u,
        None if parsed.amount.is_some() || !parsed.supported_methods.is_empty() => {
            return Err(
                "Invalid cashu payment request: currency unit ('u') is required when amount or supported methods are set"
                    .to_string(),
            );
        }
        None => "sat".to_string(),
    };
    if unit != "sat" {
        return Err(format!("Cashu payments in '{unit}' are not supported"));
    }
    let amount = parsed
        .amount
        .ok_or_else(|| "Cashu request has no amount".to_string())?;
    if amount == 0 {
        return Err("Cashu request amount must be positive".to_string());
    }
    if amount > MAX_PAYMENT_SATS {
        return Err(format!(
            "Payment of {amount} sats exceeds the {MAX_PAYMENT_SATS} sat safety cap"
        ));
    }
    if parsed.mints.is_empty() {
        return Err("Cashu request lists no mints".to_string());
    }
    if let Some(ref cond) = parsed.nut10 {
        nostrblue_protocol::cashu_types::nut10_request_to_spending_conditions(cond)?;
    }
    Ok(CashuDetails {
        amount,
        unit,
        mints: parsed.mints,
        description: parsed.description.as_deref().map(sanitize_server_text),
        nut10: parsed.nut10,
    })
}

/// Pay a cashu challenge with the local wallet: picks the first accepted
/// mint the wallet holds tokens for, sends exactly `amount` sats of ecash
/// (swap + serialize handled by the wallet store), and returns the `cashuB`
/// token for the retry header. Requires the `cashu` feature.
#[cfg(feature = "cashu")]
pub async fn pay_with_cashu(details: &CashuDetails) -> Result<BlossomPaymentProof, String> {
    if details.amount > MAX_PAYMENT_SATS {
        return Err(format!(
            "Payment of {} sats exceeds the {MAX_PAYMENT_SATS} sat safety cap",
            details.amount
        ));
    }
    crate::lifecycle::pay_blossom_cashu(
        details.mints.clone(),
        details.amount,
        details.nut10.clone(),
    )
    .await
}

#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) static PAYMENT_QUEUE_TEST_LOCK: tokio::sync::Mutex<()> =
    tokio::sync::Mutex::const_new(());

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "cashu")]
    #[test]
    fn decodes_nut_24_creqa_example() {
        // NUT-18 §Example encoded request (in-band variant of NUT-24).
        let request = "creqApWF0gaNhdGVub3N0cmFheKlucHJvZmlsZTFxeTI4d3VtbjhnaGo3dW45ZDNzaGp0bnl2OWtoMnVld2Q5aHN6OW1od2RlbjV0ZTB3ZmprY2N0ZTljdXJ4dmVuOWVlaHFjdHJ2NWhzenJ0aHdkZW41dGUwZGVoaHh0bnZkYWtxcWd5ZGFxeTdjdXJrNDM5eWtwdGt5c3Y3dWRoZGh1NjhzdWNtMjk1YWtxZWZkZWhrZjBkNDk1Y3d1bmw1YWeBgmFuYjE3YWloYjdhOTAxNzZhYQphdWNzYXRhbYF4Imh0dHBzOi8vbm9mZWVzLnRlc3RudXQuY2FzaHUuc3BhY2U=";
        let details = decode_cashu_request(request).unwrap();
        assert_eq!(details.amount, 10);
        assert_eq!(details.unit, "sat");
        assert_eq!(details.mints, ["https://nofees.testnut.cashu.space"]);
    }

    #[cfg(feature = "cashu")]
    #[test]
    fn decodes_nut_26_creqb_example() {
        // NUT-26 §Example bech32m-encoded request: 1000 sat, one mint.
        // NUT-24 requires wallets to support BOTH creqA and creqB formats.
        let request = "CREQB1QYQQWER9D4HNZV3NQGQQSQQQQQQQQQQRAQPSQQGQQSQQZQG9QQVXSAR5WPEN5TE0D45KUAPWV4UXZMTSD3JJUCM0D5RQQRJRDANXVET9YPCXZ7TDV4H8GXHR3TQ";
        let details = decode_cashu_request(request).unwrap();
        assert_eq!(details.amount, 1000);
        assert_eq!(details.unit, "sat");
        assert_eq!(details.mints, ["https://mint.example.com"]);
    }

    #[cfg(feature = "cashu")]
    #[test]
    fn rejects_excessive_cashu_amount_upfront() {
        use base64::Engine as _;
        let mut data = Vec::new();
        let map = serde_json::json!({
            "a": MAX_PAYMENT_SATS + 1,
            "u": "sat",
            "m": ["https://mint.example"]
        });
        ciborium::into_writer(&map, &mut data).unwrap();
        let req = format!("creqA{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(data));
        let err = decode_cashu_request(&req).unwrap_err();
        assert!(err.contains("safety cap"), "unexpected error: {err}");
    }

    #[cfg(feature = "cashu")]
    #[test]
    fn rejects_non_creq_and_wrong_unit() {
        use base64::Engine as _;
        assert!(decode_cashu_request("cashuAtoken").is_err());
        // cdk's creqA parser uses the URL-safe alphabet (padding-indifferent),
        // so the test vector is URL_SAFE-encoded to match.
        let wrong_unit: String = {
            let mut data = Vec::new();
            let map = serde_json::json!({"a": 5, "u": "usd", "m": ["https://m.example"]});
            ciborium::into_writer(&map, &mut data).unwrap();
            format!(
                "creqA{}",
                base64::engine::general_purpose::URL_SAFE.encode(&data)
            )
        };
        assert!(decode_cashu_request(&wrong_unit).is_err());
    }

    #[cfg(feature = "cashu")]
    #[test]
    fn decodes_quoted_cashu_request_and_preserves_validated_p2pk_nut10() {
        use nostrblue_protocol::nips::cashu_req::{CashuNut10SecretRequest, CashuPaymentRequest};

        let secp = bitcoin::secp256k1::Secp256k1::new();
        let sk1 = bitcoin::secp256k1::SecretKey::from_slice(&[0x11; 32]).unwrap();
        let pk1_compressed = bitcoin::secp256k1::PublicKey::from_secret_key(&secp, &sk1).to_string();
        let sk2 = bitcoin::secp256k1::SecretKey::from_slice(&[0x22; 32]).unwrap();
        let (pk2_xonly, _) = bitcoin::secp256k1::PublicKey::from_secret_key(&secp, &sk2).x_only_public_key();
        let pk2_hex = pk2_xonly.to_string();

        let req = CashuPaymentRequest {
            amount: Some(42),
            unit: Some("sat".to_string()),
            mints: vec!["https://mint.example".to_string()],
            nut10: Some(CashuNut10SecretRequest {
                kind: "P2PK".to_string(),
                data: pk1_compressed.clone(),
                tags: Some(vec![
                    vec!["pubkeys".to_string(), pk2_hex.clone()],
                    vec!["locktime".to_string(), "1800000000".to_string()],
                    vec!["refund".to_string(), pk2_hex],
                    vec!["n_sigs".to_string(), "1".to_string()],
                    vec!["sigflag".to_string(), "SIG_INPUTS".to_string()],
                ]),
            }),
            ..Default::default()
        };
        let quoted = format!("\"{}\"", req.to_creqa_string());
        let details = decode_cashu_request(&quoted).expect("valid P2PK request should decode");
        assert_eq!(details.amount, 42);
        let nut10 = details.nut10.expect("nut10 locking condition must be preserved");
        assert_eq!(nut10.kind, "P2PK");
        assert_eq!(nut10.data, pk1_compressed);
    }

    #[cfg(feature = "cashu")]
    #[test]
    fn rejects_unsupported_or_malformed_nut10_conditions() {
        use nostrblue_protocol::nips::cashu_req::{CashuNut10SecretRequest, CashuPaymentRequest};

        let secp = bitcoin::secp256k1::Secp256k1::new();
        let sk = bitcoin::secp256k1::SecretKey::from_slice(&[0x44; 32]).unwrap();
        let pk = bitcoin::secp256k1::PublicKey::from_secret_key(&secp, &sk).to_string();

        let make_req = |nut10: CashuNut10SecretRequest| {
            CashuPaymentRequest {
                amount: Some(15),
                unit: Some("sat".to_string()),
                mints: vec!["https://mint.example".to_string()],
                nut10: Some(nut10),
                ..Default::default()
            }
            .to_creqa_string()
        };

        // Non-P2PK (e.g. HTLC) must be rejected, never silently dropped.
        let htlc = make_req(CashuNut10SecretRequest {
            kind: "HTLC".to_string(),
            data: "aa".repeat(32),
            tags: None,
        });
        assert!(
            decode_cashu_request(&htlc)
                .unwrap_err()
                .contains("Unsupported NUT-10")
        );

        // Invalid P2PK pubkey data.
        let bad_pk = make_req(CashuNut10SecretRequest {
            kind: "P2PK".to_string(),
            data: "not-a-pubkey".to_string(),
            tags: None,
        });
        assert!(decode_cashu_request(&bad_pk).is_err());

        // Unknown tag must be rejected so no locking condition is silently dropped.
        let unknown_tag = make_req(CashuNut10SecretRequest {
            kind: "P2PK".to_string(),
            data: pk.clone(),
            tags: Some(vec![vec!["custom_lock".to_string(), "1".to_string()]]),
        });
        assert!(decode_cashu_request(&unknown_tag).is_err());

        // Invalid sigflag value.
        let bad_sigflag = make_req(CashuNut10SecretRequest {
            kind: "P2PK".to_string(),
            data: pk.clone(),
            tags: Some(vec![vec!["sigflag".to_string(), "SIG_UNKNOWN".to_string()]]),
        });
        assert!(decode_cashu_request(&bad_sigflag).is_err());

        // Zero locktime.
        let zero_locktime = make_req(CashuNut10SecretRequest {
            kind: "P2PK".to_string(),
            data: pk.clone(),
            tags: Some(vec![vec!["locktime".to_string(), "0".to_string()]]),
        });
        assert!(decode_cashu_request(&zero_locktime).is_err());

        // Delegated `nut10_request_to_spending_conditions` catches semantic NUT-11 errors:
        // 1. `refund` tag without `locktime`
        let refund_no_locktime = make_req(CashuNut10SecretRequest {
            kind: "P2PK".to_string(),
            data: pk.clone(),
            tags: Some(vec![vec!["refund".to_string(), pk.clone()]]),
        });
        assert!(decode_cashu_request(&refund_no_locktime).is_err());

        // 2. Duplicate standard tag (`n_sigs`)
        let dup_nsigs = make_req(CashuNut10SecretRequest {
            kind: "P2PK".to_string(),
            data: pk.clone(),
            tags: Some(vec![
                vec!["n_sigs".to_string(), "1".to_string()],
                vec!["n_sigs".to_string(), "1".to_string()],
            ]),
        });
        assert!(decode_cashu_request(&dup_nsigs).is_err());

        // 3. `n_sigs` exceeding unique spend keys
        let impossible_nsigs = make_req(CashuNut10SecretRequest {
            kind: "P2PK".to_string(),
            data: pk,
            tags: Some(vec![vec!["n_sigs".to_string(), "2".to_string()]]),
        });
        assert!(decode_cashu_request(&impossible_nsigs).is_err());
    }

    #[cfg(feature = "cashu")]
    #[test]
    fn rejects_cashu_request_missing_unit_when_amount_or_sm_set() {
        use nostrblue_protocol::nips::cashu_req::{CashuPaymentRequest, CashuSupportedMethod};

        let missing_unit_with_amount = CashuPaymentRequest {
            amount: Some(50),
            unit: None,
            mints: vec!["https://mint.example".to_string()],
            ..Default::default()
        }
        .to_creqa_string();
        let err = decode_cashu_request(&missing_unit_with_amount).unwrap_err();
        assert!(
            err.contains("currency unit ('u') is required"),
            "unexpected error: {err}"
        );

        let missing_unit_with_sm = CashuPaymentRequest {
            amount: None,
            unit: None,
            mints: vec!["https://mint.example".to_string()],
            supported_methods: vec![CashuSupportedMethod {
                method: "bolt11".to_string(),
                fee: Some(1),
            }],
            ..Default::default()
        }
        .to_creqa_string();
        let err_sm = decode_cashu_request(&missing_unit_with_sm).unwrap_err();
        assert!(
            err_sm.contains("currency unit ('u') is required"),
            "unexpected error: {err_sm}"
        );
    }

    #[test]
    fn amountless_lightning_invoice_refused() {
        // A well-formed but amountless invoice must be rejected, not paid.
        // (Generated offline; signature is irrelevant for this check.)
        let amountless = "lnbc1p5nnthqsp5syyhqwdgs9nvzdyy9fmr2l3x34rlyajqz6sewcgmzp09g9dh87ljspp5qqqyqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqgq9q9qyysgqfqqqqqqqqqqqqqqqsqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq";
        assert!(parse_lightning_request(amountless).is_err());
    }

    fn signed_bolt11(msats: u64, created_secs: u64, expiry_secs: u64) -> String {
        use bitcoin::hashes::{sha256::Hash as Sha256, Hash as _};
        use bitcoin::secp256k1::{ecdsa::RecoverableSignature, Message, Secp256k1, SecretKey};
        use lightning_invoice::{Currency, InvoiceBuilder, PaymentSecret};
        let secp = Secp256k1::new();
        let secret = SecretKey::from_slice(&[0x33; 32]).unwrap();
        InvoiceBuilder::new(Currency::Bitcoin)
            .amount_milli_satoshis(msats)
            .description("blossom payment".to_string())
            .payment_hash(Sha256::hash(b"blossom-test-preimage"))
            .payment_secret(PaymentSecret([0x44; 32]))
            .duration_since_epoch(std::time::Duration::from_secs(created_secs))
            .expiry_time(std::time::Duration::from_secs(expiry_secs))
            .min_final_cltv_expiry_delta(40)
            .build_signed(|hash: &Message| -> RecoverableSignature {
                secp.sign_ecdsa_recoverable(hash, &secret)
            })
            .unwrap()
            .to_string()
    }

    #[test]
    fn parse_lightning_request_rejects_expired_and_over_cap_and_accepts_fresh() {
        let now = crate::platform::timestamp::now_secs();
        // Expired invoice (created 2 hours ago, 1-hour expiry) -> rejected.
        let expired = signed_bolt11(10_000, now.saturating_sub(7200), 3600);
        assert!(
            parse_lightning_request(&expired).is_err(),
            "expired BOLT11 invoice must be rejected"
        );
        // Fresh invoice within cap -> accepted.
        let fresh = signed_bolt11(50_000, now, 3600);
        let parsed = parse_lightning_request(&fresh).expect("fresh invoice accepted");
        assert_eq!(parsed.amount_sats, 50);
        // Fresh invoice exceeding MAX_PAYMENT_SATS -> rejected.
        let over_cap = signed_bolt11((MAX_PAYMENT_SATS + 1) * 1000, now, 3600);
        assert!(
            parse_lightning_request(&over_cap).is_err(),
            "invoice above MAX_PAYMENT_SATS must be rejected"
        );
    }

    #[test]
    fn proof_key_includes_operation_and_cursor_and_canonical_origin_preserves_port() {
        let with_port = nostr::types::Url::parse("https://blossom.example:8443/upload").unwrap();
        assert_eq!(canonical_origin(&with_port), "https://blossom.example:8443");

        let default_port = nostr::types::Url::parse("https://blossom.example:443/upload").unwrap();
        assert_eq!(canonical_origin(&default_port), "https://blossom.example");

        let media_key = proof_key("https://blossom.example:8443", "abc", PaymentOperation::Media, None);
        let upload_key = proof_key("https://blossom.example:8443", "abc", PaymentOperation::Upload, None);
        let delete_key = proof_key("https://blossom.example:8443", "abc", PaymentOperation::Delete, None);
        assert_ne!(media_key, upload_key);
        assert_ne!(upload_key, delete_key);

        let list_p1 = proof_key("https://blossom.example:8443", "pk", PaymentOperation::List, None);
        let list_p2 = proof_key(
            "https://blossom.example:8443",
            "pk",
            PaymentOperation::List,
            Some("deadbeef"),
        );
        assert_ne!(list_p1, list_p2);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[tokio::test]
    async fn fifo_queue_serializes_concurrent_402_prompts_without_cancelling_peer() {
        let _lock = PAYMENT_QUEUE_TEST_LOCK.lock().await;
        reset();
        reset_test_cashu_reclaimed_count();

        let prompt_a = PaymentPrompt {
            server: "https://server-a.example".to_string(),
            sha256: "aa".repeat(32),
            requests: Vec::new(),
            reason: Some("server A fee".to_string()),
            operation: PaymentOperation::Upload,
            cursor: None,
        };
        let prompt_b = PaymentPrompt {
            server: "https://server-b.example".to_string(),
            sha256: "bb".repeat(32),
            requests: Vec::new(),
            reason: Some("server B fee".to_string()),
            operation: PaymentOperation::Upload,
            cursor: None,
        };

        assert!(prompt_for_payment(prompt_a.clone()));
        assert!(prompt_for_payment(prompt_b.clone()));

        // Server A must remain displayed at the head (Server B queued behind it).
        assert_eq!(
            active_prompt_snapshot().as_ref().map(|p| p.server.as_str()),
            Some("https://server-a.example")
        );

        let waiter_a = tokio::spawn(async move {
            wait_for_proof(
                "https://server-a.example",
                &"aa".repeat(32),
                PaymentOperation::Upload,
                None,
            )
            .await
        });
        let waiter_b = tokio::spawn(async move {
            wait_for_proof(
                "https://server-b.example",
                &"bb".repeat(32),
                PaymentOperation::Upload,
                None,
            )
            .await
        });
        tokio::task::yield_now().await;

        // Dismiss Server A -> Server A resolves None, Server B promotes to head!
        dismiss_prompt();
        assert_eq!(waiter_a.await.unwrap(), None);
        assert_eq!(
            active_prompt_snapshot().as_ref().map(|p| p.server.as_str()),
            Some("https://server-b.example"),
            "dismissing Server A must promote Server B instead of cancelling it"
        );

        // Submit proof for Server B -> Server B receives its proof and queue drains.
        let proof_b = BlossomPaymentProof {
            method: "cashu".to_string(),
            proof: "cashuBtesttoken".to_string(),
        };
        submit_proof(
            "https://server-b.example",
            &"bb".repeat(32),
            PaymentOperation::Upload,
            None,
            proof_b.clone(),
        );
        assert_eq!(waiter_b.await.unwrap(), Some(proof_b));
        assert!(active_prompt_snapshot().is_none());

        reset();
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[tokio::test]
    async fn dropped_waiter_reclaims_cashu_and_promotes_next_prompt() {
        let _lock = PAYMENT_QUEUE_TEST_LOCK.lock().await;
        reset();
        reset_test_cashu_reclaimed_count();

        let prompt_a = PaymentPrompt {
            server: "https://drop-a.example".to_string(),
            sha256: "cc".repeat(32),
            requests: Vec::new(),
            reason: None,
            operation: PaymentOperation::Upload,
            cursor: None,
        };
        let prompt_b = PaymentPrompt {
            server: "https://drop-b.example".to_string(),
            sha256: "dd".repeat(32),
            requests: Vec::new(),
            reason: None,
            operation: PaymentOperation::Upload,
            cursor: None,
        };
        assert!(prompt_for_payment(prompt_a));
        assert!(prompt_for_payment(prompt_b));

        // Waiter A times out quickly -> must advance queue head to Server B.
        let timed_out = wait_for_proof_with_timeout(
            "https://drop-a.example",
            &"cc".repeat(32),
            PaymentOperation::Upload,
            None,
            std::time::Duration::from_millis(20),
        )
        .await;
        assert!(timed_out.is_none());
        assert_eq!(
            active_prompt_snapshot().as_ref().map(|p| p.server.as_str()),
            Some("https://drop-b.example"),
            "timed-out head waiter must promote next queued prompt"
        );

        // Late Cashu proof submitted for exited waiter A must be reclaimed immediately.
        submit_proof(
            "https://drop-a.example",
            &"cc".repeat(32),
            PaymentOperation::Upload,
            None,
            BlossomPaymentProof {
                method: "cashu".to_string(),
                proof: "cashuBstranded".to_string(),
            },
        );
        assert_eq!(test_cashu_reclaimed_count(), 1);

        // Settled Lightning payment blocks cross-tier re-prompt for same (server, sha256).
        let waiter_b = tokio::spawn(async move {
            wait_for_proof(
                "https://drop-b.example",
                &"dd".repeat(32),
                PaymentOperation::Upload,
                None,
            )
            .await
        });
        tokio::task::yield_now().await;
        submit_proof(
            "https://drop-b.example",
            &"dd".repeat(32),
            PaymentOperation::Upload,
            None,
            BlossomPaymentProof {
                method: "lightning".to_string(),
                proof: "11".repeat(32),
            },
        );
        assert!(waiter_b.await.unwrap().is_some());
        assert!(has_settled_non_refundable_payment(
            "https://drop-b.example",
            &"dd".repeat(32)
        ));
        // Trying to prompt again for the same (server, sha256) under a different
        // PaymentOperation (e.g. Media -> Upload) MUST be refused.
        assert!(!prompt_for_payment(PaymentPrompt {
            server: "https://drop-b.example".to_string(),
            sha256: "dd".repeat(32),
            requests: Vec::new(),
            reason: None,
            operation: PaymentOperation::Media,
            cursor: None,
        }));

        reset();
    }
}
