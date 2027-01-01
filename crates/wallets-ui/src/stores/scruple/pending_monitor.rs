//! Owner-auth failure classification (`BlockedMintQuoteTracker`), active-watch windowing,
//! and local double-deposit tracking (`PaidDepositTracker`) for Scruple pending L1 ↔ eCash ops.

use std::collections::BTreeMap;

use nostrblue_protocol::scruple_types::{MintQuote, MintQuoteState, ScrupleError};
use serde::{Deserialize, Serialize};

/// Grace period (seconds) past `expiry_unix` during which an unfunded/pending quote remains
/// actively watched before transitioning to passive startup/manual late-deposit recovery.
pub const ACTIVE_WATCH_GRACE_SECS: u64 = 3_600;

/// Classification of terminal owner-auth mint claim errors (`HTTP 401 / code 1007` or legacy unbound).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MintClaimFailureKind {
    /// Federation rejected the SQIsign claim signature (`HTTP 401`, SIP-0002 code `1007`).
    MintAuthFailed,
    /// Legacy quote has no bound `claim_pubkey` and cannot be claimed automatically.
    LegacyUnboundQuote,
}

/// Persisted record for a mint quote blocked by a terminal owner-auth failure.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockedMintQuoteEntry {
    pub quote_id: String,
    pub fed_id: String,
    pub kind: MintClaimFailureKind,
    pub detail: String,
    pub guidance: String,
    pub blocked_at: u64,
}

/// Persisted double-deposit guard mapping paid quote IDs & vault addresses to L1 txids.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaidDepositTracker {
    /// `quote_id -> l1_txid`
    #[serde(default)]
    pub by_quote_id: BTreeMap<String, String>,
    /// `lowercased_vault_address -> l1_txid`
    #[serde(default)]
    pub by_address: BTreeMap<String, String>,
    /// Explicitly dismissed unfunded `Unpaid` quote IDs (auto-cleared if mint later detects payment).
    #[serde(default)]
    pub dismissed_unpaid: Vec<String>,
}

impl PaidDepositTracker {
    pub fn storage_key(pubkey: &str) -> String {
        Self::storage_key_for_compartment(pubkey, None)
    }

    /// Compartment-scoped storage key: Root (`None`/empty) preserves the legacy key while
    /// SIP-0003 derived/imported sub-seeds append `:{storage_namespace}` for strict isolation.
    pub fn storage_key_for_compartment(
        pubkey: &str,
        compartment_namespace: Option<&str>,
    ) -> String {
        let base = format!(
            "nostr_blue_scruple_paid_deposits_{}",
            pubkey.trim().to_ascii_lowercase()
        );
        match compartment_namespace
            .map(str::trim)
            .filter(|ns| !ns.is_empty())
        {
            Some(ns) => format!("{base}:{}", ns.to_ascii_lowercase()),
            None => base,
        }
    }

    pub fn load(pubkey: &str) -> Self {
        Self::load_for_compartment(pubkey, None)
    }

    pub fn load_for_compartment(pubkey: &str, compartment_namespace: Option<&str>) -> Self {
        crate::platform::storage::get(&Self::storage_key_for_compartment(
            pubkey,
            compartment_namespace,
        ))
        .unwrap_or_default()
    }

    pub fn save(&self, pubkey: &str) {
        self.save_for_compartment(pubkey, None);
    }

    pub fn save_for_compartment(&self, pubkey: &str, compartment_namespace: Option<&str>) {
        let _ = crate::platform::storage::set(
            &Self::storage_key_for_compartment(pubkey, compartment_namespace),
            self,
        );
    }

    pub fn record_paid(&mut self, quote_id: &str, address: &str, txid: &str) {
        let norm_tx = txid.trim().to_ascii_lowercase();
        self.by_quote_id.insert(quote_id.to_string(), norm_tx.clone());
        self.by_address
            .insert(address.trim().to_ascii_lowercase(), norm_tx);
        self.dismissed_unpaid.retain(|q| q != quote_id);
        while self.by_quote_id.len() > 200 {
            if let Some(first) = self.by_quote_id.keys().next().cloned() {
                self.by_quote_id.remove(&first);
            }
        }
        while self.by_address.len() > 200 {
            if let Some(first) = self.by_address.keys().next().cloned() {
                self.by_address.remove(&first);
            }
        }
    }

    pub fn existing_txid(&self, quote_id: &str, address: &str) -> Option<String> {
        self.by_quote_id
            .get(quote_id)
            .cloned()
            .or_else(|| self.by_address.get(&address.trim().to_ascii_lowercase()).cloned())
    }

    pub fn dismiss_unpaid(&mut self, quote_id: &str) {
        if !self.dismissed_unpaid.iter().any(|q| q == quote_id) {
            self.dismissed_unpaid.push(quote_id.to_string());
        }
        if self.dismissed_unpaid.len() > 200 {
            self.dismissed_unpaid.drain(0..self.dismissed_unpaid.len() - 200);
        }
    }

    pub fn is_dismissed_unpaid(&self, quote_id: &str) -> bool {
        self.dismissed_unpaid.iter().any(|q| q == quote_id)
    }

    pub fn clear_for_txid(&mut self, txid: &str) {
        let norm = txid.trim().to_ascii_lowercase();
        self.by_quote_id.retain(|_, v| v != &norm);
        self.by_address.retain(|_, v| v != &norm);
    }
}

/// Classify terminal SIP-0002 owner-auth errors so background monitors stop spinning
/// and surface clear operator-recovery guidance in the wallet UI.
///
/// Strictly classifies ONLY `MintAuthFailed`, `HTTP 401 / code 1007`, and `LegacyUnboundQuote` —
/// NEVER `HTTP 500 / code 1007` or `HTTP 401 / code 1000` (`P1-1`).
pub fn classify_mint_claim_failure(err: &ScrupleError) -> Option<(MintClaimFailureKind, String)> {
    match err {
        ScrupleError::MintAuthFailed(_)
        | ScrupleError::Api {
            status: 401,
            code: 1007,
            ..
        } => Some((
            MintClaimFailureKind::MintAuthFailed,
            "This deposit quote is bound to a different SQIsign claim key than your active wallet phrase (HTTP 401 / code 1007). Verify you are using the original 24-word Funding Key or contact the mint operator with your quote ID and L1 txid."
                .to_string(),
        )),
        ScrupleError::LegacyUnboundQuote(_) => Some((
            MintClaimFailureKind::LegacyUnboundQuote,
            "This legacy deposit quote has no bound owner claim key and cannot be claimed automatically. Contact the mint operator with your quote ID and L1 transaction ID."
                .to_string(),
        )),
        _ => None,
    }
}

/// Determine whether a mint quote warrants active background polling right now.
/// Expired quotes stay persisted for 30-day `monitor_until_unix` late-deposit recovery
/// (checked on startup & manual sync), without burning battery/bandwidth every 15s.
pub fn is_mint_quote_actively_watchable(
    quote: &MintQuote,
    now_secs: u64,
    is_locally_paid: bool,
    is_blocked: bool,
) -> bool {
    if is_blocked {
        return false;
    }
    match quote.state {
        MintQuoteState::SeenMempool | MintQuoteState::Paid => true,
        MintQuoteState::Unpaid => {
            is_locally_paid || now_secs <= quote.expiry_unix.saturating_add(ACTIVE_WATCH_GRACE_SECS)
        }
        MintQuoteState::Issued | MintQuoteState::Expired | MintQuoteState::DoubleSpendDetected => {
            false
        }
    }
}

/// Persistent per-account tracker of owner-auth-blocked mint quotes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockedMintQuoteTracker {
    #[serde(default)]
    pub entries: BTreeMap<String, BlockedMintQuoteEntry>,
}

impl BlockedMintQuoteTracker {
    pub fn storage_key(pubkey: &str) -> String {
        Self::storage_key_for_compartment(pubkey, None)
    }

    /// Compartment-scoped storage key: Root (`None`/empty) preserves the legacy key while
    /// SIP-0003 derived/imported sub-seeds append `:{storage_namespace}` so opening a sub-seed
    /// never wipes Root's blocked-quote entries.
    pub fn storage_key_for_compartment(
        pubkey: &str,
        compartment_namespace: Option<&str>,
    ) -> String {
        let base = format!(
            "nostr_blue_scruple_blocked_quotes_{}",
            pubkey.trim().to_ascii_lowercase()
        );
        match compartment_namespace
            .map(str::trim)
            .filter(|ns| !ns.is_empty())
        {
            Some(ns) => format!("{base}:{}", ns.to_ascii_lowercase()),
            None => base,
        }
    }

    pub fn load(pubkey: &str) -> Self {
        Self::load_for_compartment(pubkey, None)
    }

    pub fn load_for_compartment(pubkey: &str, compartment_namespace: Option<&str>) -> Self {
        crate::platform::storage::get(&Self::storage_key_for_compartment(
            pubkey,
            compartment_namespace,
        ))
        .unwrap_or_default()
    }

    pub fn save(&self, pubkey: &str) {
        self.save_for_compartment(pubkey, None);
    }

    pub fn save_for_compartment(&self, pubkey: &str, compartment_namespace: Option<&str>) {
        let _ = crate::platform::storage::set(
            &Self::storage_key_for_compartment(pubkey, compartment_namespace),
            self,
        );
    }

    pub fn record_if_terminal(
        &mut self,
        quote_id: &str,
        fed_id: &str,
        err: &ScrupleError,
        now_secs: u64,
    ) -> bool {
        let Some((kind, guidance)) = classify_mint_claim_failure(err) else {
            return false;
        };
        self.entries.insert(
            quote_id.to_string(),
            BlockedMintQuoteEntry {
                quote_id: quote_id.to_string(),
                fed_id: fed_id.to_string(),
                kind,
                detail: err.to_string(),
                guidance,
                blocked_at: now_secs,
            },
        );
        true
    }

    pub fn is_blocked(&self, quote_id: &str) -> bool {
        self.entries.contains_key(quote_id)
    }

    pub fn remove(&mut self, quote_id: &str) {
        self.entries.remove(quote_id);
    }

    pub fn retain_open(&mut self, open_quote_ids: &[String]) {
        self.entries
            .retain(|qid, _| open_quote_ids.iter().any(|o| o == qid));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_owner_auth_and_legacy_unbound_failures() {
        let err_401 = ScrupleError::Api {
            status: 401,
            code: 1007,
            detail: "bad sig".into(),
        };
        let (kind, _) = classify_mint_claim_failure(&err_401).unwrap();
        assert_eq!(kind, MintClaimFailureKind::MintAuthFailed);

        let err_legacy = ScrupleError::LegacyUnboundQuote("no claim_pubkey".into());
        let (kind, _) = classify_mint_claim_failure(&err_legacy).unwrap();
        assert_eq!(kind, MintClaimFailureKind::LegacyUnboundQuote);

        let transient = ScrupleError::Transport("timeout".into());
        assert!(classify_mint_claim_failure(&transient).is_none());

        // Strict `P1-1`: NEVER classify HTTP 500/code 1007 or HTTP 401/code 1000 as terminal auth block!
        let err_500_1007 = ScrupleError::Api {
            status: 500,
            code: 1007,
            detail: "internal server error".into(),
        };
        assert!(classify_mint_claim_failure(&err_500_1007).is_none());

        let err_401_1000 = ScrupleError::Api {
            status: 401,
            code: 1000,
            detail: "gateway proxy auth".into(),
        };
        assert!(classify_mint_claim_failure(&err_401_1000).is_none());
    }

    #[test]
    fn tracker_storage_keys_isolate_sub_seed_compartments_from_root() {
        let pk = "AA".repeat(32);
        let pk_lower = "aa".repeat(32);

        // Root (`None` or empty) stays strictly on the legacy storage key.
        assert_eq!(
            BlockedMintQuoteTracker::storage_key_for_compartment(&pk, None),
            format!("nostr_blue_scruple_blocked_quotes_{pk_lower}")
        );
        assert_eq!(
            BlockedMintQuoteTracker::storage_key_for_compartment(&pk, Some("   ")),
            BlockedMintQuoteTracker::storage_key(&pk)
        );
        assert_eq!(
            PaidDepositTracker::storage_key_for_compartment(&pk, None),
            format!("nostr_blue_scruple_paid_deposits_{pk_lower}")
        );

        // Derived and imported sub-seeds use distinct compartment-scoped keys.
        let derived_blocked =
            BlockedMintQuoteTracker::storage_key_for_compartment(&pk, Some("sub1"));
        let imported_blocked =
            BlockedMintQuoteTracker::storage_key_for_compartment(&pk, Some("imp_deadbeef"));
        assert_eq!(
            derived_blocked,
            format!("nostr_blue_scruple_blocked_quotes_{pk_lower}:sub1")
        );
        assert_eq!(
            imported_blocked,
            format!("nostr_blue_scruple_blocked_quotes_{pk_lower}:imp_deadbeef")
        );
        assert_ne!(derived_blocked, BlockedMintQuoteTracker::storage_key(&pk));
        assert_ne!(derived_blocked, imported_blocked);

        let derived_paid = PaidDepositTracker::storage_key_for_compartment(&pk, Some("sub1"));
        let imported_paid =
            PaidDepositTracker::storage_key_for_compartment(&pk, Some("imp_deadbeef"));
        assert_eq!(
            derived_paid,
            format!("nostr_blue_scruple_paid_deposits_{pk_lower}:sub1")
        );
        assert_eq!(
            imported_paid,
            format!("nostr_blue_scruple_paid_deposits_{pk_lower}:imp_deadbeef")
        );
        assert_ne!(derived_paid, PaidDepositTracker::storage_key(&pk));
    }
}
