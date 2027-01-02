//! CLINK (*Common Lightning Interface for Nostr Keys*) client store & RPC engine.
//!
//! Supports:
//! - **CLINK Offers (`noffer1…`, kind `21001`)**: request a BOLT11 invoice over
//!   ephemeral NIP-44 encrypted RPC (follows `code: 3` moved-offer redirects
//!   at most once, validates invoice signature/network/expiry/amount via
//!   [`validate_offer_invoice`]).
//! - **CLINK Debits (`ndebit1…`, kind `21002`)**: persisted per-pubkey spend-only
//!   debit connections (`CLINK_DEBITS`), one-shot `k1` replay protection,
//!   budget authorization requests (`day` / `week` / `month`), and `Ambiguous`-safe
//!   invoice payment (`pay_invoice_via_clink_debit`).
//! - **Profile discovery**: kind-0 `clink_offer` (JSON or tag) + NIP-05
//!   `.well-known/nostr.json` fallback cached in [`NIP05_CLINK_OFFER_CACHE`].
//!
//! Strictly gated to FOSS builds (`cashu | scruple | bch | spark`) — compiled
//! out completely on `playstore`.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use dioxus::prelude::*;
use dioxus_stores::{GlobalStore, Store};
use nostr::event::{Event, EventBuilder, FinalizeEvent, FinalizeUnsignedEvent, Kind, Tag};
use nostr::filter::Filter;
use nostr::key::{Keys, PublicKey};
use nostr::nips::nip44::{self, Version as Nip44Version};
use nostr::types::Timestamp;
use nostrblue_protocol::clink::{
    offer_error_code, ClinkPointerParser, DebitFrequency, DebitRequest, DebitResponse, NDebit,
    NOffer, OfferPriceType, OfferRequest, OfferResponse, SatRange, CLINK_KIND_DEBIT,
    CLINK_KIND_OFFER, CLINK_VERSION_CURRENT, CLINK_VERSION_TAG,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::stores::nostr_client::ephemeral::{ephemeral_request_response, EphemeralRpcError};
use crate::stores::{auth_store, nostr_client, profiles, signer};
use crate::utils::bolt11::{validate_invoice, InvoiceExpectation};

const STORAGE_DEBITS_PREFIX: &str = "clink_debits_v1/";
const STORAGE_OFFER_PAYEES_PREFIX: &str = "clink_offer_payees_v1/";
const MAX_CONSUMED_K1S: usize = 256;
const MAX_OFFER_PAYEES: usize = 128;
const MAX_NIP05_RESPONSE_BYTES: usize = 256 * 1024;
const OFFER_RPC_TIMEOUT: Duration = Duration::from_secs(20);
const DEBIT_PAY_RPC_TIMEOUT: Duration = Duration::from_secs(60);
const DEBIT_BUDGET_RPC_TIMEOUT: Duration = Duration::from_secs(30);
/// Maximum automatic `code: 3` redirect hops allowed per CLINK Offer request.
pub const MAX_OFFER_REDIRECT_HOPS: u8 = 1;

static IN_FLIGHT_K1S: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
static CONSUMED_K1S_MEMORY: OnceLock<Mutex<HashMap<String, Vec<String>>>> = OnceLock::new();

struct InFlightK1Guard {
    k1: String,
}

impl InFlightK1Guard {
    fn try_acquire(k1: &str) -> Option<Self> {
        let trimmed = k1.trim();
        if trimmed.is_empty() {
            return None;
        }
        let set = IN_FLIGHT_K1S.get_or_init(|| Mutex::new(HashSet::new()));
        let mut guard = set.lock().unwrap_or_else(|e| e.into_inner());
        if guard.insert(trimmed.to_string()) {
            Some(Self {
                k1: trimmed.to_string(),
            })
        } else {
            None
        }
    }
}

impl Drop for InFlightK1Guard {
    fn drop(&mut self) {
        if let Some(set) = IN_FLIGHT_K1S.get() {
            let mut guard = set.lock().unwrap_or_else(|e| e.into_inner());
            guard.remove(&self.k1);
        }
    }
}

/// Build a collision-free CLINK Debit connection ID from the service pubkey and
/// canonical `ndebit1…` pointer (avoids collisions when distinct pointers share
/// an 8-character prefix).
fn build_debit_connection_id(
    service_pubkey: &str,
    canonical_bech32: &str,
    existing_ids: &[&str],
) -> String {
    let short_pk = service_pubkey.get(..8).unwrap_or(service_pubkey);
    let digest = Sha256::digest(canonical_bech32.as_bytes());
    let hash_hex = hex::encode(&digest[..16]);
    let base = format!("clink_{short_pk}_{hash_hex}");
    if !existing_ids.contains(&base.as_str()) {
        return base;
    }
    let mut suffix = 2u32;
    loop {
        let candidate = format!("{base}_{suffix}");
        if !existing_ids.contains(&candidate.as_str()) {
            return candidate;
        }
        suffix = suffix.saturating_add(1);
    }
}

/// One saved CLINK Debit (`ndebit1…`) connection for the active account.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClinkDebitEntry {
    pub id: String,
    pub alias: String,
    pub pointer_bech32: String,
    pub service_pubkey: String,
    pub relays: Vec<String>,
    pub pointer_id: Option<String>,
    pub created_at: u64,
}

impl ClinkDebitEntry {
    /// Decode the stored `ndebit1…` pointer back into an [`NDebit`].
    pub fn parse_pointer(&self) -> Result<NDebit, String> {
        ClinkPointerParser::parse_debit(&self.pointer_bech32)
            .ok_or_else(|| "Invalid saved CLINK Debit pointer".to_string())
    }
}

/// Persisted reactive store for CLINK Debit connections (`ndebit1…`).
///
/// Every field is strictly `pub` for Dioxus 0.8 `#[derive(Store)]` compliance.
#[derive(Clone, Debug, Default, PartialEq, Eq, Store)]
pub struct ClinkDebitsStore {
    pub entries: Vec<ClinkDebitEntry>,
    pub active_id: Option<String>,
    pub loaded_pubkey: Option<String>,
    pub consumed_k1s: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct PersistedClinkDebits {
    entries: Vec<ClinkDebitEntry>,
    active_id: Option<String>,
    #[serde(default)]
    consumed_k1s: Vec<String>,
}

/// Correlation record mapping a Lightning payment hash from a CLINK Offer
/// invoice to the recipient's Nostr pubkey for activity & receipt display.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClinkOfferPayeeRecord {
    pub payment_hash: String,
    pub recipient_pubkey: String,
    pub offer_bech32: String,
    pub recorded_at: u64,
}

/// Global store of connected CLINK Debit wallets for the current account.
pub static CLINK_DEBITS: GlobalStore<ClinkDebitsStore> = Global::new(ClinkDebitsStore::default);

/// Bounded O(1) reactive cache of NIP-05 `clink_offer` lookups keyed by
/// `"{pubkey_lower}:{nip05_lower}"`.
pub static NIP05_CLINK_OFFER_CACHE: GlobalEntityStore<String, Option<String>> =
    Global::new(|| EntityMap::new(256));

fn current_pubkey_lower() -> Option<String> {
    let raw = if dioxus::core::Runtime::try_current().is_some() {
        auth_store::AUTH_STATE.peek().pubkey.clone()
    } else {
        auth_store::mirrored_pubkey()
    };
    raw.map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
}

fn debits_storage_key(pk_lower: &str) -> String {
    format!("{STORAGE_DEBITS_PREFIX}{pk_lower}")
}

fn payees_storage_key(pk_lower: &str) -> String {
    format!("{STORAGE_OFFER_PAYEES_PREFIX}{pk_lower}")
}

fn persist_store(pk_lower: &str, state: &ClinkDebitsStore) {
    let persisted = PersistedClinkDebits {
        entries: state.entries.clone(),
        active_id: state.active_id.clone(),
        consumed_k1s: state.consumed_k1s.clone(),
    };
    let _ = crate::platform::storage::set(&debits_storage_key(pk_lower), &persisted);
}

/// Hydrate [`CLINK_DEBITS`] from per-pubkey storage for the current account.
pub fn load_for_current_account() {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let Some(pk_lower) = current_pubkey_lower() else {
        return;
    };
    let mut store = CLINK_DEBITS.resolve();
    if store.loaded_pubkey().peek().as_deref() == Some(pk_lower.as_str()) {
        return;
    }
    let mut persisted: PersistedClinkDebits =
        crate::platform::storage::get(&debits_storage_key(&pk_lower)).unwrap_or_default();
    if let Some(mem_k1s) = CONSUMED_K1S_MEMORY
        .get()
        .and_then(|m| m.lock().unwrap_or_else(|e| e.into_inner()).get(&pk_lower).cloned())
    {
        for k1 in mem_k1s {
            record_consumed_k1_in_list(&mut persisted.consumed_k1s, &k1);
        }
    }
    store.set(ClinkDebitsStore {
        entries: persisted.entries,
        active_id: persisted.active_id,
        loaded_pubkey: Some(pk_lower),
        consumed_k1s: persisted.consumed_k1s,
    });
}

/// Pure-memory logout reset called by `src/stores/account_reset.rs`.
/// Performs zero storage or network I/O.
pub fn reset_clink_memory() {
    if dioxus::core::Runtime::try_current().is_some() {
        CLINK_DEBITS.resolve().set(ClinkDebitsStore::default());
        NIP05_CLINK_OFFER_CACHE.resolve().clear_entries();
    }
}

/// Trim [`NIP05_CLINK_OFFER_CACHE`] to at most `max_entries` under memory pressure.
pub fn trim_nip05_offer_cache(max_entries: usize) {
    if dioxus::core::Runtime::try_current().is_some() {
        let _ = NIP05_CLINK_OFFER_CACHE.resolve().trim_lru(max_entries);
    }
}

/// Whether the active account has a connected CLINK Debit wallet.
pub fn has_active_debit() -> bool {
    active_debit_entry().is_some()
}

/// Untracked snapshot of the currently active [`ClinkDebitEntry`].
pub fn active_debit_entry() -> Option<ClinkDebitEntry> {
    dioxus::core::Runtime::try_current()?;
    load_for_current_account();
    let state = CLINK_DEBITS.resolve().peek().clone();
    if let Some(ref id) = state.active_id
        && let Some(found) = state.entries.iter().find(|e| &e.id == id)
    {
        return Some(found.clone());
    }
    state.entries.first().cloned()
}

/// Reactive snapshot of the currently active [`ClinkDebitEntry`] for UI components.
pub fn active_debit_entry_tracked() -> Option<ClinkDebitEntry> {
    load_for_current_account();
    let store = CLINK_DEBITS.resolve();
    let active_id = store.active_id().read().clone();
    let entries = store.entries().read().clone();
    if let Some(ref id) = active_id
        && let Some(found) = entries.iter().find(|e| &e.id == id)
    {
        return Some(found.clone());
    }
    entries.first().cloned()
}

/// Add and persist a new CLINK Debit (`ndebit1…`) connection.
pub fn add_debit_connection(
    raw_pointer: &str,
    alias: Option<&str>,
) -> Result<ClinkDebitEntry, String> {
    let parsed = ClinkPointerParser::parse_debit(raw_pointer)
        .ok_or_else(|| "Invalid CLINK Debit pointer (expected ndebit1…)".to_string())?;
    let pk_lower = current_pubkey_lower().ok_or("Sign in before adding a CLINK Debit wallet")?;
    load_for_current_account();

    let canonical_bech32 = parsed.encode()?;
    let mut store = CLINK_DEBITS.resolve();
    let mut state = store.peek().clone();

    if let Some(existing) = state
        .entries
        .iter()
        .find(|e| e.pointer_bech32 == canonical_bech32)
        .cloned()
    {
        state.active_id = Some(existing.id.clone());
        state.loaded_pubkey = Some(pk_lower.clone());
        store.set(state.clone());
        persist_store(&pk_lower, &state);
        return Ok(existing);
    }

    let now = crate::platform::timestamp::now_secs();
    let short_pk = parsed.pubkey.get(..8).unwrap_or(&parsed.pubkey);
    let clean_alias = alias
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("CLINK Debit ({short_pk}…)"));
    let existing_ids: Vec<&str> = state.entries.iter().map(|e| e.id.as_str()).collect();
    let id = build_debit_connection_id(&parsed.pubkey, &canonical_bech32, &existing_ids);
    let entry = ClinkDebitEntry {
        id: id.clone(),
        alias: clean_alias,
        pointer_bech32: canonical_bech32,
        service_pubkey: parsed.pubkey,
        relays: parsed.relays,
        pointer_id: parsed.pointer,
        created_at: now,
    };
    state.entries.push(entry.clone());
    state.active_id = Some(id);
    state.loaded_pubkey = Some(pk_lower.clone());
    store.set(state.clone());
    persist_store(&pk_lower, &state);
    Ok(entry)
}

/// Remove a saved CLINK Debit connection by ID.
pub fn remove_debit_connection(id: &str) {
    let Some(pk_lower) = current_pubkey_lower() else {
        return;
    };
    load_for_current_account();
    let mut store = CLINK_DEBITS.resolve();
    let mut state = store.peek().clone();
    state.entries.retain(|e| e.id != id);
    if state.active_id.as_deref() == Some(id) {
        state.active_id = state.entries.first().map(|e| e.id.clone());
    }
    state.loaded_pubkey = Some(pk_lower.clone());
    store.set(state.clone());
    persist_store(&pk_lower, &state);
}

/// Rename a saved CLINK Debit connection by ID.
pub fn rename_debit_connection(id: &str, new_alias: &str) {
    let trimmed = new_alias.trim();
    if trimmed.is_empty() {
        return;
    }
    let Some(pk_lower) = current_pubkey_lower() else {
        return;
    };
    load_for_current_account();
    let mut store = CLINK_DEBITS.resolve();
    let mut state = store.peek().clone();
    if let Some(entry) = state.entries.iter_mut().find(|e| e.id == id) {
        entry.alias = trimmed.to_string();
        state.loaded_pubkey = Some(pk_lower.clone());
        store.set(state.clone());
        persist_store(&pk_lower, &state);
    }
}

/// Switch the active CLINK Debit connection used by the payment coordinator and `/wallet`.
pub fn set_active_debit_id(id: &str) {
    let Some(pk_lower) = current_pubkey_lower() else {
        return;
    };
    load_for_current_account();
    let mut store = CLINK_DEBITS.resolve();
    let mut state = store.peek().clone();
    if state.entries.iter().any(|e| e.id == id) {
        state.active_id = Some(id.to_string());
        state.loaded_pubkey = Some(pk_lower.clone());
        store.set(state.clone());
        persist_store(&pk_lower, &state);
    }
}

fn record_consumed_k1_in_list(list: &mut Vec<String>, k1: &str) -> bool {
    let trimmed = k1.trim();
    if trimmed.is_empty() || list.iter().any(|seen| seen == trimmed) {
        return false;
    }
    list.push(trimmed.to_string());
    if list.len() > MAX_CONSUMED_K1S {
        let excess = list.len() - MAX_CONSUMED_K1S;
        list.drain(0..excess);
    }
    true
}

fn is_k1_consumed_for_account(pk_lower: &str, k1: &str) -> bool {
    let pk = pk_lower.trim().to_ascii_lowercase();
    let k1_trimmed = k1.trim();
    if pk.is_empty() || k1_trimmed.is_empty() {
        return false;
    }
    if let Some(map) = CONSUMED_K1S_MEMORY.get() {
        let guard = map.lock().unwrap_or_else(|e| e.into_inner());
        if guard
            .get(&pk)
            .is_some_and(|list| list.iter().any(|seen| seen == k1_trimmed))
        {
            return true;
        }
    }
    if dioxus::core::Runtime::try_current().is_some() {
        let store = CLINK_DEBITS.resolve();
        if store.loaded_pubkey().peek().as_deref() == Some(pk.as_str())
            && store
                .consumed_k1s()
                .peek()
                .iter()
                .any(|seen| seen == k1_trimmed)
        {
            return true;
        }
    }
    let persisted: PersistedClinkDebits =
        crate::platform::storage::get(&debits_storage_key(&pk)).unwrap_or_default();
    persisted.consumed_k1s.iter().any(|seen| seen == k1_trimmed)
}

/// Persist a consumed single-use CLINK Debit `k1` directly against `pk_lower`'s
/// storage slot (`clink_debits_v1/{pk_lower}`) and per-account memory cache,
/// independent of whether the user has since logged out or switched accounts.
///
/// Updates in-memory `CLINK_DEBITS` only if `pk_lower` is still the active account.
pub fn mark_k1_consumed_for_account(pk_lower: &str, k1: &str) {
    let pk = pk_lower.trim().to_ascii_lowercase();
    let k1_trimmed = k1.trim();
    if pk.is_empty() || k1_trimmed.is_empty() {
        return;
    }
    {
        let map = CONSUMED_K1S_MEMORY.get_or_init(|| Mutex::new(HashMap::new()));
        let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard.entry(pk.clone()).or_default();
        record_consumed_k1_in_list(entry, k1_trimmed);
    }
    let storage_key = debits_storage_key(&pk);
    let mut persisted: PersistedClinkDebits =
        crate::platform::storage::get(&storage_key).unwrap_or_default();
    if record_consumed_k1_in_list(&mut persisted.consumed_k1s, k1_trimmed) {
        let _ = crate::platform::storage::set(&storage_key, &persisted);
    }
    if dioxus::core::Runtime::try_current().is_some()
        && current_pubkey_lower().as_deref() == Some(pk.as_str())
    {
        let mut store = CLINK_DEBITS.resolve();
        if store.loaded_pubkey().peek().as_deref() == Some(pk.as_str()) {
            let mut state = store.peek().clone();
            if record_consumed_k1_in_list(&mut state.consumed_k1s, k1_trimmed) {
                store.set(state);
            }
        }
    }
}

/// Record a `payment_hash -> recipient_pubkey` correlation for a CLINK Offer
/// invoice so unified activity and receipts can display the payee's Nostr profile.
pub fn record_clink_offer_payee(payment_hash: &str, recipient_pubkey: &str, offer_bech32: &str) {
    let Some(pk_lower) = current_pubkey_lower() else {
        return;
    };
    let hash_clean = payment_hash.trim().to_ascii_lowercase();
    if hash_clean.is_empty() || recipient_pubkey.trim().is_empty() {
        return;
    }
    let key = payees_storage_key(&pk_lower);
    let mut records: Vec<ClinkOfferPayeeRecord> =
        crate::platform::storage::get(&key).unwrap_or_default();
    records.retain(|r| r.payment_hash != hash_clean);
    records.push(ClinkOfferPayeeRecord {
        payment_hash: hash_clean,
        recipient_pubkey: recipient_pubkey.trim().to_string(),
        offer_bech32: offer_bech32.trim().to_string(),
        recorded_at: crate::platform::timestamp::now_secs(),
    });
    if records.len() > MAX_OFFER_PAYEES {
        let excess = records.len() - MAX_OFFER_PAYEES;
        records.drain(0..excess);
    }
    let _ = crate::platform::storage::set(&key, &records);
}

/// Look up a recorded CLINK Offer payee by Lightning payment hash.
pub fn lookup_clink_offer_payee(payment_hash: &str) -> Option<ClinkOfferPayeeRecord> {
    let pk_lower = current_pubkey_lower()?;
    let hash_clean = payment_hash.trim().to_ascii_lowercase();
    if hash_clean.is_empty() {
        return None;
    }
    let records: Vec<ClinkOfferPayeeRecord> =
        crate::platform::storage::get(&payees_storage_key(&pk_lower)).unwrap_or_default();
    records.into_iter().find(|r| r.payment_hash == hash_clean)
}

// ---------------------------------------------------------------------------
// Offer invoice validation (pure, unit-tested)
// ---------------------------------------------------------------------------

/// Result of checking a CLINK Offer's returned BOLT11 invoice against the
/// offer's price policy and the amount the user requested.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OfferInvoiceCheck {
    /// Invoice amount matches the offer's fixed price or the user's requested sats.
    Matches { sats: u64 },
    /// Invoice is cryptographically valid and whole-sat, but its final amount
    /// came from a dynamic (`Variable`) or unpriced offer and requires explicit
    /// user approval in the pre-send review step before paying.
    NeedsApproval { sats: u64 },
    /// Invoice failed signature, network, expiry, whole-sat, or amount checks.
    Rejected(String),
}

/// Validate a BOLT11 invoice returned by a CLINK Offer service.
///
/// Always checks:
/// 1. Valid BOLT11 recovery signature, mainnet Bitcoin, and non-expired (60s margin).
/// 2. Explicit positive whole-satoshi amount (`msats > 0 && msats % 1000 == 0`).
/// 3. Consistency with [`NOffer::price_type`] and `requested_sats`.
pub fn validate_offer_invoice(
    bolt11: &str,
    offer: &NOffer,
    requested_sats: Option<u64>,
) -> OfferInvoiceCheck {
    let parsed = match validate_invoice(bolt11, InvoiceExpectation::default()) {
        Ok(inv) => inv,
        Err(reason) => return OfferInvoiceCheck::Rejected(reason),
    };
    let Some(msats) = parsed.amount_milli_satoshis() else {
        return OfferInvoiceCheck::Rejected(
            "CLINK offer returned an amountless Lightning invoice".to_string(),
        );
    };
    if msats == 0 || msats % 1000 != 0 {
        return OfferInvoiceCheck::Rejected(
            "CLINK offer invoice must specify a positive whole-satoshi amount".to_string(),
        );
    }
    let sats = msats / 1000;
    match offer.price_type {
        OfferPriceType::Fixed => match offer.price_sats {
            Some(expected) if expected == sats => OfferInvoiceCheck::Matches { sats },
            Some(expected) => OfferInvoiceCheck::Rejected(format!(
                "Invoice amount ({sats} sats) does not match fixed offer price ({expected} sats)"
            )),
            None => OfferInvoiceCheck::NeedsApproval { sats },
        },
        OfferPriceType::Spontaneous => match requested_sats {
            Some(expected) if expected == sats => OfferInvoiceCheck::Matches { sats },
            Some(expected) => OfferInvoiceCheck::Rejected(format!(
                "Invoice amount ({sats} sats) does not match requested amount ({expected} sats)"
            )),
            None => OfferInvoiceCheck::NeedsApproval { sats },
        },
        OfferPriceType::Variable => match requested_sats {
            Some(expected) if expected == sats => OfferInvoiceCheck::Matches { sats },
            _ => OfferInvoiceCheck::NeedsApproval { sats },
        },
    }
}

// ---------------------------------------------------------------------------
// CLINK Offer RPC (`kind:21001`)
// ---------------------------------------------------------------------------

/// Material differences between an original CLINK Offer (`noffer1…`) and a
/// `code: 3` (`EXPIRED_OR_MOVED`) redirect target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OfferRedirectChanges {
    pub pubkey_changed: bool,
    pub price_type_changed: bool,
    pub price_sats_changed: bool,
    pub currency_changed: bool,
    pub pointer_changed: bool,
    pub relays_changed: bool,
}

impl OfferRedirectChanges {
    /// Returns `true` whenever the redirect modifies payee identity, pricing
    /// model, fixed price, or display currency — requiring explicit user
    /// re-confirmation before following.
    pub fn requires_user_confirmation(&self) -> bool {
        self.pubkey_changed
            || self.price_type_changed
            || self.price_sats_changed
            || self.currency_changed
    }
}

fn normalized_currency(currency: Option<&str>) -> Option<String> {
    currency
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_uppercase)
}

/// Compare an original CLINK Offer against a redirected `code: 3` offer.
pub fn compare_redirected_offer(original: &NOffer, redirected: &NOffer) -> OfferRedirectChanges {
    OfferRedirectChanges {
        pubkey_changed: !original.pubkey.eq_ignore_ascii_case(&redirected.pubkey),
        price_type_changed: original.price_type != redirected.price_type,
        price_sats_changed: original.price_sats != redirected.price_sats,
        currency_changed: normalized_currency(original.currency.as_deref())
            != normalized_currency(redirected.currency.as_deref()),
        pointer_changed: original.pointer != redirected.pointer,
        relays_changed: original.relays != redirected.relays,
    }
}

fn is_same_offer_target(a: &NOffer, b: &NOffer) -> bool {
    a.pubkey.eq_ignore_ascii_case(&b.pubkey)
        && a.pointer == b.pointer
        && a.relays == b.relays
        && a.price_type == b.price_type
        && a.price_sats == b.price_sats
        && normalized_currency(a.currency.as_deref()) == normalized_currency(b.currency.as_deref())
}

/// Outcome of requesting a Lightning invoice from a CLINK Offer (`noffer1…`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OfferRequestOutcome {
    Invoice {
        bolt11: String,
        active_offer: NOffer,
        amount_check: OfferInvoiceCheck,
    },
    /// Service responded `code: 3` (`EXPIRED_OR_MOVED`) pointing to an offer
    /// with a changed payee pubkey, price, price type, or currency. Never
    /// followed automatically — UI must display the diff and obtain explicit
    /// user approval before requesting from `redirected_offer`.
    RedirectRequiresConfirmation {
        original_offer: NOffer,
        redirected_offer: NOffer,
        redirected_bech32: String,
        changes: OfferRedirectChanges,
        message: Option<String>,
    },
    InvalidAmount {
        message: String,
        range: Option<SatRange>,
    },
    Error(String),
}

async fn resolve_target_relays(pointer_relays: &[String]) -> Vec<String> {
    if !pointer_relays.is_empty() {
        return pointer_relays.to_vec();
    }
    let Some(client) = nostr_client::get_client() else {
        return Vec::new();
    };
    nostr_client::connected_read_relay_urls(&client, "clink_rpc")
        .await
        .into_iter()
        .map(|u| u.to_string())
        .collect()
}

fn event_matches_reply(
    ev: &Event,
    expected_kind: u16,
    expected_author: &PublicKey,
    expected_recipient: &PublicKey,
    expected_req_id: &nostr::event::EventId,
) -> bool {
    if ev.kind != Kind::Custom(expected_kind) || &ev.pubkey != expected_author {
        return false;
    }
    let expected_p = expected_recipient.to_hex();
    let expected_e = expected_req_id.to_hex();
    let has_p = ev.tags.iter().any(|t| {
        let s = t.as_slice();
        s.first().map(String::as_str) == Some("p")
            && s.get(1).is_some_and(|v| v.eq_ignore_ascii_case(&expected_p))
    });
    let has_e = ev.tags.iter().any(|t| {
        let s = t.as_slice();
        s.first().map(String::as_str) == Some("e")
            && s.get(1).is_some_and(|v| v.eq_ignore_ascii_case(&expected_e))
    });
    has_p && has_e && ev.verify().is_ok()
}

/// Request a BOLT11 Lightning invoice from a CLINK Offer (`noffer1…`).
///
/// Uses a throwaway ephemeral Nostr keypair for privacy (no user signer prompt).
/// Benign `code: 3` (`EXPIRED_OR_MOVED`) redirects that preserve payee pubkey,
/// price type, price amount, and currency are followed at most once; redirects
/// that change payee or pricing terms stop and return
/// [`OfferRequestOutcome::RedirectRequiresConfirmation`].
pub async fn request_offer_invoice(
    offer: &NOffer,
    amount_sats: Option<u64>,
    description: Option<&str>,
) -> OfferRequestOutcome {
    request_offer_invoice_with_max_hops(offer, amount_sats, description, MAX_OFFER_REDIRECT_HOPS)
        .await
}

/// Request a BOLT11 Lightning invoice from a CLINK Offer with an explicit
/// redirect hop limit (clamped to [`MAX_OFFER_REDIRECT_HOPS`]).
///
/// Call with `max_redirect_hops = 0` when retrying a user-confirmed redirect so
/// the total redirect chain remains strictly bounded.
pub async fn request_offer_invoice_with_max_hops(
    offer: &NOffer,
    amount_sats: Option<u64>,
    description: Option<&str>,
    max_redirect_hops: u8,
) -> OfferRequestOutcome {
    let hop_budget = max_redirect_hops.min(MAX_OFFER_REDIRECT_HOPS);
    let mut current_offer = offer.clone();

    for hop in 0..=hop_budget {
        let service_pk = match PublicKey::from_hex(&current_offer.pubkey) {
            Ok(pk) => pk,
            Err(e) => {
                return OfferRequestOutcome::Error(format!(
                    "Invalid CLINK offer service pubkey: {e}"
                ));
            }
        };
        let relays = resolve_target_relays(&current_offer.relays).await;
        if relays.is_empty() {
            return OfferRequestOutcome::Error(
                "No relays available to contact this CLINK offer service.".to_string(),
            );
        }

        let payload = OfferRequest::for_offer(&current_offer, amount_sats, description);
        let json = match serde_json::to_string(&payload) {
            Ok(j) => j,
            Err(e) => {
                return OfferRequestOutcome::Error(format!(
                    "Failed to serialize CLINK offer request: {e}"
                ));
            }
        };

        let ephemeral = Keys::generate();
        let encrypted = match nip44::encrypt(
            ephemeral.secret_key(),
            &service_pk,
            &json,
            Nip44Version::V2,
        ) {
            Ok(ct) => ct,
            Err(e) => {
                return OfferRequestOutcome::Error(format!(
                    "Failed to encrypt CLINK offer request: {e}"
                ));
            }
        };

        let req_event = match EventBuilder::new(Kind::Custom(CLINK_KIND_OFFER), encrypted)
            .tag(Tag::public_key(service_pk))
            .custom_created_at(Timestamp::from(crate::platform::timestamp::now_secs()))
            .finalize(&ephemeral)
        {
            Ok(ev) => ev,
            Err(e) => {
                return OfferRequestOutcome::Error(format!(
                    "Failed to sign CLINK offer request: {e}"
                ));
            }
        };

        let response_filter = Filter::new()
            .kind(Kind::Custom(CLINK_KIND_OFFER))
            .author(service_pk)
            .pubkey(ephemeral.public_key())
            .event(req_event.id);

        let eph_for_cb = ephemeral.clone();
        let req_id = req_event.id;
        let rpc_res = ephemeral_request_response(
            &relays,
            &req_event,
            response_filter,
            OFFER_RPC_TIMEOUT,
            "clink_offer_request",
            move |ev| {
                let eph = eph_for_cb.clone();
                async move {
                    if !event_matches_reply(
                        &ev,
                        CLINK_KIND_OFFER,
                        &service_pk,
                        &eph.public_key(),
                        &req_id,
                    ) {
                        return None;
                    }
                    let plaintext =
                        nip44::decrypt(eph.secret_key(), &service_pk, &ev.content).ok()?;
                    let resp = serde_json::from_str::<OfferResponse>(&plaintext).ok()?;
                    if resp.is_success() || resp.error.is_some() || resp.code.is_some() {
                        Some(resp)
                    } else {
                        None
                    }
                }
            },
        )
        .await;

        let resp = match rpc_res {
            Ok(r) => r,
            Err(err) => return OfferRequestOutcome::Error(err.to_string()),
        };

        if let Some(bolt11) = resp.bolt11.filter(|s| !s.trim().is_empty()) {
            // Always validate the invoice against the user's original offer
            // expectations (never an unconfirmed redirected offer).
            let amount_check = validate_offer_invoice(&bolt11, offer, amount_sats);
            return OfferRequestOutcome::Invoice {
                bolt11,
                active_offer: current_offer,
                amount_check,
            };
        }

        if resp.code == Some(offer_error_code::EXPIRED_OR_MOVED)
            && let Some(next_bech32) = resp.latest.as_deref().map(str::trim).filter(|s| !s.is_empty())
        {
            if hop >= hop_budget {
                return OfferRequestOutcome::Error(
                    "CLINK offer redirect limit exceeded".to_string(),
                );
            }
            match ClinkPointerParser::parse_offer(next_bech32) {
                Some(next_offer) => {
                    if is_same_offer_target(&current_offer, &next_offer)
                        || is_same_offer_target(offer, &next_offer)
                    {
                        return OfferRequestOutcome::Error(
                            "CLINK offer redirected back to the same pointer".to_string(),
                        );
                    }
                    let changes = compare_redirected_offer(offer, &next_offer);
                    if changes.requires_user_confirmation() {
                        return OfferRequestOutcome::RedirectRequiresConfirmation {
                            original_offer: offer.clone(),
                            redirected_offer: next_offer,
                            redirected_bech32: next_bech32.to_string(),
                            changes,
                            message: resp.error,
                        };
                    }
                    current_offer = next_offer;
                    continue;
                }
                None => {
                    return OfferRequestOutcome::Error(
                        "CLINK offer moved to an invalid pointer".to_string(),
                    );
                }
            }
        }

        if resp.code == Some(offer_error_code::INVALID_AMOUNT) {
            let message = resp
                .error
                .unwrap_or_else(|| "Amount outside allowed range".to_string());
            return OfferRequestOutcome::InvalidAmount {
                message,
                range: resp.range,
            };
        }

        let msg = match (resp.error, resp.code) {
            (Some(m), Some(c)) => format!("{m} (code {c})"),
            (Some(m), None) => m,
            (None, Some(c)) => format!("CLINK offer error (code {c})"),
            (None, None) => "CLINK offer service returned an error".to_string(),
        };
        return OfferRequestOutcome::Error(msg);
    }

    OfferRequestOutcome::Error("CLINK offer redirected more than once".to_string())
}

// ---------------------------------------------------------------------------
// CLINK Debit RPC (`kind:21002`)
// ---------------------------------------------------------------------------

/// Outcome of paying a Lightning invoice via a connected CLINK Debit (`ndebit1…`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClinkDebitPayOutcome {
    Paid { preimage: Option<String> },
    Failed { before_publish: bool, reason: String },
    Ambiguous(String),
}

async fn execute_debit_rpc<P>(
    debit: &NDebit,
    request: &DebitRequest,
    timeout: Duration,
    context: &str,
    on_published: P,
) -> Result<DebitResponse, EphemeralRpcError>
where
    P: FnOnce(),
{
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err(EphemeralRpcError::PublishFailed(
            "Sign in with a Nostr signer to use CLINK Debits.".to_string(),
        ));
    }
    let Some(active_signer) = signer::get_signer() else {
        return Err(EphemeralRpcError::PublishFailed(
            "No active Nostr signer available.".to_string(),
        ));
    };
    let blue_signer = active_signer.as_nostr_signer();
    let user_pk = blue_signer
        .get_public_key()
        .await
        .map_err(|e| EphemeralRpcError::PublishFailed(format!("Signer pubkey error: {e}")))?;

    let service_pk = PublicKey::from_hex(&debit.pubkey)
        .map_err(|e| EphemeralRpcError::PublishFailed(format!("Invalid debit pubkey: {e}")))?;
    let relays = resolve_target_relays(&debit.relays).await;
    if relays.is_empty() {
        return Err(EphemeralRpcError::NoRelays);
    }

    let json = serde_json::to_string(request)
        .map_err(|e| EphemeralRpcError::PublishFailed(format!("Serialize debit request: {e}")))?;
    let encrypted = blue_signer
        .nip44_encrypt(&service_pk, &json)
        .await
        .map_err(|e| EphemeralRpcError::PublishFailed(format!("NIP-44 encrypt failed: {e}")))?;

    let unsigned = EventBuilder::new(Kind::Custom(CLINK_KIND_DEBIT), encrypted)
        .tag(Tag::public_key(service_pk))
        .tag(Tag::custom(
            CLINK_VERSION_TAG,
            vec![CLINK_VERSION_CURRENT.to_string()],
        ))
        .custom_created_at(Timestamp::from(crate::platform::timestamp::now_secs()))
        .finalize_unsigned(user_pk);
    let req_event = blue_signer
        .sign_event(unsigned)
        .await
        .map_err(|e| EphemeralRpcError::PublishFailed(format!("Sign debit event failed: {e}")))?;

    let response_filter = Filter::new()
        .kind(Kind::Custom(CLINK_KIND_DEBIT))
        .author(service_pk)
        .pubkey(user_pk)
        .event(req_event.id);

    let req_id = req_event.id;
    let signer_for_cb = blue_signer.clone();
    nostr_client::ephemeral::ephemeral_request_response_with_on_published(
        &relays,
        &req_event,
        response_filter,
        timeout,
        context,
        on_published,
        move |ev| {
            let s = signer_for_cb.clone();
            async move {
                if !event_matches_reply(&ev, CLINK_KIND_DEBIT, &service_pk, &user_pk, &req_id) {
                    return None;
                }
                let plaintext = s.nip44_decrypt(&service_pk, &ev.content).await.ok()?;
                serde_json::from_str::<DebitResponse>(&plaintext).ok()
            }
        },
    )
    .await
}

fn should_consume_k1_after_rpc(res: &Result<DebitResponse, EphemeralRpcError>) -> bool {
    match res {
        Ok(_) => true,
        Err(EphemeralRpcError::TimedOut | EphemeralRpcError::StreamClosed) => true,
        Err(
            EphemeralRpcError::NoRelays
            | EphemeralRpcError::Connect(_)
            | EphemeralRpcError::Subscribe(_)
            | EphemeralRpcError::PublishFailed(_),
        ) => false,
    }
}

fn map_debit_rpc_outcome(res: Result<DebitResponse, EphemeralRpcError>) -> ClinkDebitPayOutcome {
    match res {
        Ok(resp) => {
            if resp.is_ok() {
                ClinkDebitPayOutcome::Paid {
                    preimage: resp
                        .preimage
                        .map(|p| p.trim().to_string())
                        .filter(|p| !p.is_empty()),
                }
            } else {
                ClinkDebitPayOutcome::Failed {
                    before_publish: false,
                    reason: resp
                        .failure_detail()
                        .unwrap_or_else(|| "CLINK debit service declined the payment.".to_string()),
                }
            }
        }
        Err(
            EphemeralRpcError::NoRelays
            | EphemeralRpcError::Connect(_)
            | EphemeralRpcError::Subscribe(_)
            | EphemeralRpcError::PublishFailed(_),
        ) => ClinkDebitPayOutcome::Failed {
            before_publish: true,
            reason: "Could not deliver CLINK debit request to wallet relays.".to_string(),
        },
        Err(EphemeralRpcError::TimedOut | EphemeralRpcError::StreamClosed) => {
            ClinkDebitPayOutcome::Ambiguous(
                "CLINK debit payment timed out waiting for confirmation. Check your CLINK wallet before retrying to avoid paying twice."
                    .to_string(),
            )
        }
    }
}

/// Pay a BOLT11 Lightning invoice through a CLINK Debit (`ndebit1…`) connection.
///
/// Enforces single-use `k1` pointer replay protection: blocks concurrent
/// in-flight reuse, runs the RPC and `InFlightK1Guard` inside a detached task
/// so UI unmount/cancellation never drops replay protection or leaks the
/// ephemeral client, and persists `k1` directly against the originating account
/// pubkey even if the user logs out or switches accounts mid-flight.
pub async fn pay_invoice_via_clink_debit(
    debit: &NDebit,
    bolt11: &str,
    amount_sats: Option<u64>,
    description: Option<String>,
) -> ClinkDebitPayOutcome {
    let Some(origin_pk) = current_pubkey_lower() else {
        return ClinkDebitPayOutcome::Failed {
            before_publish: true,
            reason: "Sign in with a Nostr signer to use CLINK Debits.".to_string(),
        };
    };

    let k1_guard = if let Some(ref k1) = debit.k1 {
        if is_k1_consumed_for_account(&origin_pk, k1) {
            return ClinkDebitPayOutcome::Failed {
                before_publish: true,
                reason: "This single-use CLINK debit pointer (k1) has already been used."
                    .to_string(),
            };
        }
        match InFlightK1Guard::try_acquire(k1) {
            Some(guard) => Some(guard),
            None => {
                return ClinkDebitPayOutcome::Failed {
                    before_publish: true,
                    reason: "A payment with this single-use CLINK debit pointer (k1) is already in progress."
                        .to_string(),
                };
            }
        }
    } else {
        None
    };

    let request = DebitRequest::pay_invoice(debit, bolt11.to_string(), amount_sats, description);
    let debit_owned = debit.clone();
    let k1_owned = debit_owned.k1.clone();
    let origin_pk_owned = origin_pk.clone();

    let (tx, rx) = tokio::sync::oneshot::channel::<ClinkDebitPayOutcome>();
    let run_body = async move {
        // Keep `_k1_guard` alive inside the detached task until both the RPC
        // and per-account `k1` persistence finish, even if the UI unmounts.
        let _k1_guard = k1_guard;
        let origin_pk_on_pub = origin_pk_owned.clone();
        let k1_on_pub = k1_owned.clone();
        let rpc_res = execute_debit_rpc(
            &debit_owned,
            &request,
            DEBIT_PAY_RPC_TIMEOUT,
            "clink_debit_pay",
            move || {
                // Persist `k1` replay protection immediately once a relay accepts
                // the debit request so a hard page reload or crash during the
                // 60s response wait cannot allow the single-use pointer to be
                // reused.
                if let Some(ref k1) = k1_on_pub {
                    mark_k1_consumed_for_account(&origin_pk_on_pub, k1);
                }
            },
        )
        .await;

        if should_consume_k1_after_rpc(&rpc_res)
            && let Some(ref k1) = k1_owned
        {
            mark_k1_consumed_for_account(&origin_pk_owned, k1);
        }

        let _ = tx.send(map_debit_rpc_outcome(rpc_res));
    };

    if dioxus::core::Runtime::try_current().is_some() {
        crate::platform::spawn::spawn_forever_catch_unwind("clink_debit_pay", run_body);
        match rx.await {
            Ok(outcome) => outcome,
            Err(_) => ClinkDebitPayOutcome::Ambiguous(
                "CLINK debit payment task ended unexpectedly. Check your CLINK wallet before retrying to avoid paying twice."
                    .to_string(),
            ),
        }
    } else {
        run_body.await;
        rx.await.unwrap_or_else(|_| {
            ClinkDebitPayOutcome::Ambiguous(
                "CLINK debit payment task ended unexpectedly. Check your CLINK wallet before retrying to avoid paying twice."
                    .to_string(),
            )
        })
    }
}

/// Request a spending budget authorization (`day` / `week` / `month` or one-time)
/// from a CLINK Debit (`ndebit1…`) wallet.
pub async fn request_clink_budget(
    debit: &NDebit,
    amount_sats: u64,
    frequency: Option<DebitFrequency>,
    description: Option<String>,
) -> Result<(), String> {
    if debit.is_session() {
        return Err(
            "Single-use CLINK session pointers (k1) do not support budget requests.".to_string(),
        );
    }
    if amount_sats == 0 {
        return Err("Budget amount must be greater than 0 sats.".to_string());
    }
    let request = DebitRequest::request_budget(debit, amount_sats, frequency, description);
    match execute_debit_rpc(
        debit,
        &request,
        DEBIT_BUDGET_RPC_TIMEOUT,
        "clink_debit_budget",
        || {},
    )
    .await
    {
        Ok(resp) if resp.is_ok() => Ok(()),
        Ok(resp) => Err(resp
            .failure_detail()
            .unwrap_or_else(|| "CLINK debit budget request declined.".to_string())),
        Err(e) => Err(e.to_string()),
    }
}

// ---------------------------------------------------------------------------
// Profile CLINK Offer discovery (`kind:0` + NIP-05 fallback)
// ---------------------------------------------------------------------------

fn nip05_cache_key(pubkey_hex: &str, nip05: &str) -> String {
    format!(
        "{}:{}",
        pubkey_hex.trim().to_ascii_lowercase(),
        nip05.trim().to_ascii_lowercase()
    )
}

/// Resolve a user's CLINK Offer (`noffer1…`) from cached `kind:0` metadata,
/// falling back to NIP-05 `.well-known/nostr.json` (cached in
/// [`NIP05_CLINK_OFFER_CACHE`]).
///
/// Set `user_initiated = false` for silent background probes so full SOCKS5/Tor
/// privacy mode suppresses automatic third-party domain fetches.
pub async fn resolve_profile_clink_offer(
    pubkey_hex: &str,
    nip05: Option<&str>,
    user_initiated: bool,
) -> Option<NOffer> {
    if let Some(profile) = profiles::get_cached_profile(pubkey_hex)
        && let Some(raw) = profile.clink_offer.as_deref()
        && let Some(offer) = ClinkPointerParser::parse_offer(raw)
    {
        return Some(offer);
    }

    let nip05_trimmed = nip05?.trim();
    if nip05_trimmed.is_empty() {
        return None;
    }

    let cache_key = nip05_cache_key(pubkey_hex, nip05_trimmed);
    if dioxus::core::Runtime::try_current().is_some()
        && let Some(cached) = NIP05_CLINK_OFFER_CACHE.resolve().peek_entry(&cache_key)
    {
        return cached.and_then(|raw| ClinkPointerParser::parse_offer(&raw));
    }

    if !user_initiated && crate::platform::http::is_full_proxy_active() {
        return None;
    }

    let (name, raw_domain) = nip05_trimmed.split_once('@')?;
    let name = name.trim();
    let raw_domain = raw_domain.trim();
    if name.is_empty() || raw_domain.is_empty() {
        return None;
    }

    let domain = crate::utils::validation::validate_public_domain(raw_domain).ok()?;
    let url = format!(
        "https://{domain}/.well-known/nostr.json?name={}",
        urlencoding::encode(name)
    );
    if crate::platform::http::validate_outbound_url(&url, false).is_err() {
        return None;
    }
    let client = crate::platform::http::http_client().ok()?;
    let resp = crate::platform::http::send_with_timeout(
        client.get(&url).header("Accept", "application/json"),
        &format!("resolve NIP-05 CLINK offer for {nip05_trimmed}"),
    )
    .await
    .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: serde_json::Value =
        crate::platform::http::read_response_json_bounded(resp, MAX_NIP05_RESPONSE_BYTES)
            .await
            .ok()?;

    // Verify NIP-05 ownership (`names[name] == pubkey_hex`) before trusting `clink_offer`.
    let names_matches = body
        .get("names")
        .and_then(|v| v.as_object())
        .and_then(|map| {
            let lower = name.to_ascii_lowercase();
            map.get(&lower)
                .or_else(|| {
                    map.iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case(name))
                        .map(|(_, v)| v)
                })
                .and_then(|v| v.as_str())
        })
        .is_some_and(|pk| pk.eq_ignore_ascii_case(pubkey_hex));

    let found_raw = if names_matches {
        nostrblue_protocol::clink::parse_nip05_clink_offer(&body, name)
    } else {
        None
    };
    if dioxus::core::Runtime::try_current().is_some() {
        NIP05_CLINK_OFFER_CACHE
            .resolve()
            .insert_entry(cache_key, found_raw.clone());
    }
    found_raw.and_then(|raw| ClinkPointerParser::parse_offer(&raw))
}

#[cfg(test)]
mod tests {
    use super::*;
    use bitcoin::hashes::{sha256, Hash};
    use bitcoin::secp256k1::{Secp256k1, SecretKey};
    use lightning_invoice::{Currency, InvoiceBuilder};

    fn signed_mainnet_invoice(msats: Option<u64>, expiry_secs: u64) -> String {
        let secp = Secp256k1::new();
        let sk = SecretKey::from_slice(&[0x11; 32]).unwrap();
        let hash = sha256::Hash::hash(b"clink-test-invoice");
        let now = std::time::Duration::from_secs(crate::platform::timestamp::now_secs());
        let mut builder = InvoiceBuilder::new(Currency::Bitcoin)
            .description("CLINK test".to_string())
            .payment_hash(hash)
            .payment_secret(lightning_invoice::PaymentSecret([0x22; 32]))
            .duration_since_epoch(now)
            .expiry_time(std::time::Duration::from_secs(expiry_secs));
        if let Some(m) = msats {
            builder = builder.amount_milli_satoshis(m);
        }
        builder
            .min_final_cltv_expiry_delta(40)
            .build_signed(|msg_hash| secp.sign_ecdsa_recoverable(msg_hash, &sk))
            .unwrap()
            .to_string()
    }

    fn sample_offer(price_type: OfferPriceType, price_sats: Option<u64>) -> NOffer {
        NOffer {
            relays: vec!["wss://relay.example.com".to_string()],
            pubkey: "aa".repeat(32),
            pointer: Some("coffee".to_string()),
            price_type,
            price_sats,
            currency: None,
        }
    }

    #[test]
    fn validate_offer_invoice_accepts_matching_fixed_price() {
        let inv = signed_mainnet_invoice(Some(1_000_000), 3600);
        let offer = sample_offer(OfferPriceType::Fixed, Some(1000));
        assert_eq!(
            validate_offer_invoice(&inv, &offer, None),
            OfferInvoiceCheck::Matches { sats: 1000 }
        );
    }

    #[test]
    fn validate_offer_invoice_rejects_mismatched_fixed_price() {
        let inv = signed_mainnet_invoice(Some(2_000_000), 3600);
        let offer = sample_offer(OfferPriceType::Fixed, Some(1000));
        assert!(matches!(
            validate_offer_invoice(&inv, &offer, None),
            OfferInvoiceCheck::Rejected(_)
        ));
    }

    #[test]
    fn validate_offer_invoice_rejects_amountless_and_subsat_invoices() {
        let amountless = signed_mainnet_invoice(None, 3600);
        let offer = sample_offer(OfferPriceType::Spontaneous, None);
        assert!(matches!(
            validate_offer_invoice(&amountless, &offer, Some(100)),
            OfferInvoiceCheck::Rejected(_)
        ));

        let subsat = signed_mainnet_invoice(Some(1_500), 3600);
        assert!(matches!(
            validate_offer_invoice(&subsat, &offer, Some(1)),
            OfferInvoiceCheck::Rejected(_)
        ));
    }

    #[test]
    fn validate_offer_invoice_handles_spontaneous_and_variable() {
        let inv = signed_mainnet_invoice(Some(500_000), 3600);
        let spont = sample_offer(OfferPriceType::Spontaneous, None);
        assert_eq!(
            validate_offer_invoice(&inv, &spont, Some(500)),
            OfferInvoiceCheck::Matches { sats: 500 }
        );
        assert!(matches!(
            validate_offer_invoice(&inv, &spont, Some(400)),
            OfferInvoiceCheck::Rejected(_)
        ));

        let var = sample_offer(OfferPriceType::Variable, None);
        assert_eq!(
            validate_offer_invoice(&inv, &var, None),
            OfferInvoiceCheck::NeedsApproval { sats: 500 }
        );
        assert_eq!(
            validate_offer_invoice(&inv, &var, Some(500)),
            OfferInvoiceCheck::Matches { sats: 500 }
        );
    }

    #[test]
    fn compare_redirected_offer_flags_material_changes_and_allows_benign_migration() {
        let orig = sample_offer(OfferPriceType::Fixed, Some(1000));

        // Relay + pointer migration with identical payee & price does not require confirmation.
        let mut benign = orig.clone();
        benign.relays = vec!["wss://relay2.example.com".to_string()];
        benign.pointer = Some("coffee-v2".to_string());
        let benign_diff = compare_redirected_offer(&orig, &benign);
        assert!(!benign_diff.requires_user_confirmation());
        assert!(benign_diff.relays_changed);
        assert!(benign_diff.pointer_changed);
        assert!(!is_same_offer_target(&orig, &benign));
        assert!(is_same_offer_target(&orig, &orig));

        // Swapped payee pubkey MUST require confirmation.
        let mut swapped_pk = orig.clone();
        swapped_pk.pubkey = "bb".repeat(32);
        let pk_diff = compare_redirected_offer(&orig, &swapped_pk);
        assert!(pk_diff.pubkey_changed);
        assert!(pk_diff.requires_user_confirmation());

        // Swapped price MUST require confirmation.
        let mut swapped_price = orig.clone();
        swapped_price.price_sats = Some(99_000);
        let price_diff = compare_redirected_offer(&orig, &swapped_price);
        assert!(price_diff.price_sats_changed);
        assert!(price_diff.requires_user_confirmation());

        // Swapped price type MUST require confirmation.
        let mut swapped_type = orig.clone();
        swapped_type.price_type = OfferPriceType::Variable;
        let type_diff = compare_redirected_offer(&orig, &swapped_type);
        assert!(type_diff.price_type_changed);
        assert!(type_diff.requires_user_confirmation());

        // Swapped currency MUST require confirmation.
        let mut swapped_currency = orig.clone();
        swapped_currency.currency = Some("USD".to_string());
        let curr_diff = compare_redirected_offer(&orig, &swapped_currency);
        assert!(curr_diff.currency_changed);
        assert!(curr_diff.requires_user_confirmation());
    }

    #[test]
    fn k1_is_not_consumed_on_pre_publish_errors_and_inflight_guard_blocks_races() {
        assert!(!should_consume_k1_after_rpc(&Err(EphemeralRpcError::NoRelays)));
        assert!(!should_consume_k1_after_rpc(&Err(
            EphemeralRpcError::Connect("offline".into())
        )));
        assert!(!should_consume_k1_after_rpc(&Err(
            EphemeralRpcError::Subscribe("sub fail".into())
        )));
        assert!(!should_consume_k1_after_rpc(&Err(
            EphemeralRpcError::PublishFailed("rejected".into())
        )));
        assert!(should_consume_k1_after_rpc(&Err(EphemeralRpcError::TimedOut)));
        assert!(should_consume_k1_after_rpc(&Err(
            EphemeralRpcError::StreamClosed
        )));
        let ok_resp: DebitResponse = serde_json::from_str(r#"{"res":"ok"}"#).unwrap();
        assert!(should_consume_k1_after_rpc(&Ok(ok_resp)));

        let k1 = "test-k1-race-guard-unique";
        let g1 = InFlightK1Guard::try_acquire(k1).expect("first acquire succeeds");
        assert!(
            InFlightK1Guard::try_acquire(k1).is_none(),
            "concurrent acquire for same k1 must be blocked"
        );
        drop(g1);
        assert!(
            InFlightK1Guard::try_acquire(k1).is_some(),
            "k1 must be re-acquirable after pre-publish drop"
        );
    }

    #[test]
    fn debit_connection_ids_do_not_collide_on_shared_eight_char_prefix() {
        let pk = "aa".repeat(32);
        let d1 = NDebit {
            relays: vec!["wss://relay.example.com".to_string()],
            pubkey: pk.clone(),
            pointer: Some("merchant_0001".to_string()),
            k1: None,
        };
        let d2 = NDebit {
            relays: vec!["wss://relay.example.com".to_string()],
            pubkey: pk.clone(),
            pointer: Some("merchant_0002".to_string()),
            k1: None,
        };
        let b1 = d1.encode().unwrap();
        let b2 = d2.encode().unwrap();
        let id1 = build_debit_connection_id(&pk, &b1, &[]);
        let id2 = build_debit_connection_id(&pk, &b2, &[id1.as_str()]);
        assert_ne!(id1, id2);
        assert!(id1.starts_with("clink_aaaaaaaa_"));
        assert!(id2.starts_with("clink_aaaaaaaa_"));
        // Deterministic for identical canonical pointer when not already present
        assert_eq!(id1, build_debit_connection_id(&pk, &b1, &[]));
        // Disambiguates if somehow already present
        let id1_dup = build_debit_connection_id(&pk, &b1, &[id1.as_str()]);
        assert_ne!(id1, id1_dup);
    }

    #[test]
    fn mark_k1_consumed_for_account_is_scoped_and_survives_logout_or_switch() {
        let pk_a = "11".repeat(32);
        let pk_b = "22".repeat(32);
        let k1 = "k1-account-isolation-unique-test";

        assert!(!is_k1_consumed_for_account(&pk_a, k1));
        assert!(!is_k1_consumed_for_account(&pk_b, k1));

        // Works even off-runtime / after logout (when active pubkey is None).
        mark_k1_consumed_for_account(&pk_a, k1);
        assert!(is_k1_consumed_for_account(&pk_a, k1));
        assert!(
            !is_k1_consumed_for_account(&pk_b, k1),
            "Account A consumed k1 must never bleed into Account B"
        );

        // Dedup & cap enforcement on persisted list.
        let mut list = Vec::new();
        assert!(record_consumed_k1_in_list(&mut list, "k1-a"));
        assert!(!record_consumed_k1_in_list(&mut list, "k1-a"));
        assert!(!record_consumed_k1_in_list(&mut list, "   "));
        for i in 0..(MAX_CONSUMED_K1S + 5) {
            record_consumed_k1_in_list(&mut list, &format!("k1-{i}"));
        }
        assert_eq!(list.len(), MAX_CONSUMED_K1S);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[tokio::test]
    async fn request_clink_budget_rejects_session_pointers() {
        let session_debit = NDebit {
            relays: vec!["wss://relay.example.com".to_string()],
            pubkey: "aa".repeat(32),
            pointer: Some("session-ptr".to_string()),
            k1: Some("single-use-nonce-123".to_string()),
        };
        assert!(session_debit.is_session());
        let err = request_clink_budget(&session_debit, 50_000, None, None)
            .await
            .expect_err("session pointer must be rejected for budget requests");
        assert!(
            err.to_ascii_lowercase().contains("single-use")
                || err.to_ascii_lowercase().contains("session")
                || err.to_ascii_lowercase().contains("k1"),
            "unexpected error message: {err}"
        );
    }
}
