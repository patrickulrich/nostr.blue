//! Mostro trade persistence
//!
//! Stores the user's local view of all Mostro trades they are a party to.
//! Backing store: NIP-78 (kind 30078) event with d-tag
//! `nostr.blue/p2p/trades`, content = a JSON array of [`Trade`] records.
//!
//! The daemon remains the authoritative source of truth (its database is
//! canonical). The local store is just a cache of trades the user has
//! taken or made, so they can browse their history offline and the UI can
//! show the trade view instantly on app load without re-querying relays.
//!
//! Trade records are denormalized snapshots at the moment they were
//! observed — they do NOT auto-update when the daemon's state changes.
//! The trade-detail page re-subscribes for live updates.

use dioxus::prelude::*;
use serde::{Deserialize, Serialize};
use std::result::Result;

use crate::platform::storage;
use crate::stores::auth_store;
use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use nostrblue_mostro::next_step::{
    derive_next_step, CancelActor, NextStep, NextStepInput, TradePhase,
};

/// NIP-78 d-tag for the legacy standalone trades list event.
#[cfg(test)]
pub const TRADES_D_TAG: &str = "nostr.blue/p2p/trades";


/// Legacy unscoped local cache key (migrated once on read and deleted on clear).
const LEGACY_CACHE_KEY: &str = "mostro_trades_v1";
/// Account-scoped encrypted local cache key prefix.
const SCOPED_CACHE_KEY_PREFIX: &str = "mostro_trades_v2_";
const TRADES_CIPHERTEXT_PREFIX: &str = "nip44:";

fn scoped_cache_key_for(account_pubkey: Option<&str>) -> Option<String> {
    account_pubkey
        .map(|pk| pk.trim().to_ascii_lowercase())
        .filter(|pk| !pk.is_empty())
        .or_else(|| {
            auth_store::get_pubkey()
                .map(|pk| pk.trim().to_ascii_lowercase())
                .filter(|pk| !pk.is_empty())
        })
        .map(|pk| format!("{SCOPED_CACHE_KEY_PREFIX}{pk}"))
}

fn scoped_cache_key() -> Option<String> {
    scoped_cache_key_for(None)
}

/// Bumped only if the on-wire `Trade` schema changes.
#[cfg(test)]
pub const TRADES_VERSION: u32 = 1;

/// What side of the trade the user is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TradeRole {
    /// The user is taking the order (buyer for sell orders, seller for buy orders).
    Taker,
    /// The user is the maker of the order.
    Maker,
}

/// Phase 3.5 (F15): who initiated a cancel. Drives cleanup timing — see
/// `Trade::cancel_initiator` doc.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CancelInitiator {
    /// The local user sent `Action::Cancel` (or accepted the peer's
    /// cooperative-cancel request). No slash is expected.
    User,
    /// The counterparty sent `Action::Cancel` / `CooperativeCancelInitiatedByPeer`
    /// and we accepted via `Action::Cancel`. No slash is expected from us.
    Peer,
    /// A solver/admin canceled the trade via `Action::AdminCancel`. A
    /// trailing `Action::BondSlashed` may follow within ~60s if bonds
    /// are enabled on the daemon and the admin directed a slash.
    Admin,
    /// The daemon itself canceled (timeout, expiry, etc.). Behavior
    /// matches `Admin` for safety.
    Daemon,
}

impl TradeRole {
    pub fn as_str(&self) -> &'static str {
        match self {
            TradeRole::Taker => "taker",
            TradeRole::Maker => "maker",
        }
    }
}

/// Lifecycle status of a trade from the user's perspective.
///
/// This is a derived view of the `Action` + `Status` we have most recently
/// observed from the daemon. It is not the canonical status.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TradeStatus {
    Pending,
    WaitingBuyerInvoice,
    WaitingSellerToPay,
    WaitingBond,
    WaitingTakerBond,
    WaitingMakerBond,
    Active,
    FiatSent,
    Settled,
    Success,
    Canceled,
    CancelPending,
    CooperativelyCanceled,
    CanceledByAdmin,
    Expired,
    Dispute,
    PaymentFailed,
}

impl TradeStatus {
    pub fn label(&self) -> &'static str {
        match self {
            TradeStatus::Pending => "Pending",
            TradeStatus::WaitingBuyerInvoice => "Waiting for invoice",
            TradeStatus::WaitingSellerToPay => "Waiting for payment",
            TradeStatus::WaitingBond => "Waiting for bond",
            TradeStatus::WaitingTakerBond => "Waiting for taker bond",
            TradeStatus::WaitingMakerBond => "Waiting for maker bond",
            TradeStatus::Active => "In progress",
            TradeStatus::FiatSent => "Fiat sent",
            TradeStatus::Settled => "Settling",
            TradeStatus::Success => "Completed",
            TradeStatus::Canceled => "Canceled",
            TradeStatus::CancelPending => "Cancel pending",
            TradeStatus::CooperativelyCanceled => "Cooperatively canceled",
            TradeStatus::CanceledByAdmin => "Canceled by admin",
            TradeStatus::Expired => "Expired",
            TradeStatus::Dispute => "In dispute",
            TradeStatus::PaymentFailed => "Payment failed",
        }
    }

    /// Progress rank for monotonicity guard. Stale relay events that would
    /// regress the status are silently dropped.
    pub fn progress_rank(&self) -> u8 {
        match self {
            TradeStatus::Pending => 0,
            TradeStatus::WaitingBond | TradeStatus::WaitingTakerBond | TradeStatus::WaitingMakerBond => 0,
            TradeStatus::WaitingBuyerInvoice | TradeStatus::WaitingSellerToPay => 1,
            TradeStatus::Active | TradeStatus::Dispute | TradeStatus::CancelPending => 2,
            TradeStatus::FiatSent => 3,
            TradeStatus::PaymentFailed => 4,
            TradeStatus::Settled => 5,
            TradeStatus::Success => 6,
            TradeStatus::Canceled
            | TradeStatus::Expired
            | TradeStatus::CooperativelyCanceled
            | TradeStatus::CanceledByAdmin => 7,
        }
    }

    /// Kind-aware progress rank reflecting Mostro's real waiting-phase order:
    /// - On **Buy** orders, seller pays hold invoice (`WaitingSellerToPay` = 1)
    ///   BEFORE buyer supplies payout invoice (`WaitingBuyerInvoice` = 2).
    /// - On **Sell** orders, buyer supplies payout invoice (`WaitingBuyerInvoice` = 1)
    ///   BEFORE seller pays hold invoice (`WaitingSellerToPay` = 2).
    /// - When `order_kind` is empty/unknown (e.g., Stage 1 restored skeleton
    ///   before Stage 2 enrichment), both waiting states share rank `1` so
    ///   neither blocks the other.
    pub fn progress_rank_for_kind(&self, order_kind: &str) -> u8 {
        let is_buy = order_kind.eq_ignore_ascii_case("buy");
        let is_sell = order_kind.eq_ignore_ascii_case("sell");
        match self {
            TradeStatus::Pending
            | TradeStatus::WaitingBond
            | TradeStatus::WaitingTakerBond
            | TradeStatus::WaitingMakerBond => 0,
            TradeStatus::WaitingSellerToPay => if is_buy { 1 } else if is_sell { 2 } else { 1 },
            TradeStatus::WaitingBuyerInvoice => if is_buy { 2 } else { 1 },
            TradeStatus::Active | TradeStatus::Dispute | TradeStatus::CancelPending => 3,
            TradeStatus::FiatSent => 4,
            TradeStatus::PaymentFailed => 5,
            TradeStatus::Settled => 6,
            TradeStatus::Success => 7,
            TradeStatus::Canceled
            | TradeStatus::Expired
            | TradeStatus::CooperativelyCanceled
            | TradeStatus::CanceledByAdmin => 8,
        }
    }

    /// Terminal statuses that block all further transitions.
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            TradeStatus::Canceled
                | TradeStatus::Expired
                | TradeStatus::Success
                | TradeStatus::CooperativelyCanceled
                | TradeStatus::CanceledByAdmin
        )
    }
}

/// Verifiable Lightning payout receipt delivered in `Action::PurchaseCompleted`
/// (`Payload::PayoutProof`, introduced in `mostro-core 0.18.0`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PayoutProofRecord {
    /// BOLT-11 invoice paid by Mostro.
    pub payment_request: String,
    /// Hex-encoded Lightning payment preimage proving settlement.
    pub preimage: String,
    /// Sats paid to the buyer (routing fees excluded).
    pub amount: i64,
}

/// Inline counterparty reputation snapshot delivered via `Payload::Peer.reputation`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct CounterpartyReputation {
    pub rating: f64,
    pub reviews: u32,
    pub days: u64,
}

/// A single Mostro trade record persisted to NIP-78.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Trade {
    /// Stable identifier: order id when known, otherwise the `event_id` of
    /// the kind 38383 order at take-time.
    pub order_id: String,
    /// Kind 38383 `d` tag.
    pub d_tag: String,
    /// Maker pubkey (hex). The creator of the order.
    pub maker_pubkey: String,
    /// This user's trade pubkey for the order (used to derive SharedKey for chat).
    #[serde(default, alias = "maker_trade_pubkey", skip_serializing_if = "Option::is_none")]
    pub my_trade_pubkey: Option<String>,
    /// Counterparty trade pubkey. Disclosed via `Action::FiatSentOk(Peer)`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub counterparty_pubkey: Option<String>,
    /// Solver/admin pubkey assigned to a dispute (from AdminTookDispute).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub solver_pubkey: Option<String>,
    /// Last request_id sent for this trade, used to correlate daemon responses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_request_id: Option<u64>,
    /// What side the user is on.
    pub role: TradeRole,
    /// `buy` or `sell`.
    pub kind: String,
    /// Fiat amount (string-encoded, since precision can be arbitrary).
    pub fiat_amount: String,
    /// Fiat currency code.
    pub fiat_code: String,
    /// Gross order sats amount if known (from order book, CreateOrder, Cashu
    /// escrow, or daemon `Action::Orders`); `None` for unquoted market-rate orders.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sats_amount: Option<i64>,
    /// Authoritative net satoshis the buyer receives (after Mostro's split fee),
    /// populated directly from daemon `AddInvoice`, `HoldInvoicePaymentAccepted`,
    /// or `PurchaseCompleted` (`PayoutProof.amount`). Never subtract `fee / 2`
    /// again when this field is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub buyer_net_sats: Option<i64>,
    /// Authoritative total satoshis the seller locks in escrow (including Mostro's
    /// split fee), populated from daemon `PayInvoice` or `BuyerTookOrder`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seller_total_sats: Option<i64>,
    /// Premium percentage (signed).
    pub premium: f64,
    /// Payment methods (free-form strings).
    pub payment_methods: Vec<String>,
    /// Current derived status.
    pub status: TradeStatus,
    /// Unix timestamp (seconds) when the trade was initiated.
    pub created_at: i64,
    /// Unix timestamp (seconds) of the last status change.
    pub updated_at: i64,
    /// Trade index used by the user for this trade (None in privacy mode).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trade_index: Option<u32>,
    /// Optional cached hold invoice we owe payment on (taker / sell side).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_hold_invoice: Option<String>,
    /// Optional cached payout invoice we provided (buyer side).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub my_payout_invoice: Option<String>,
    /// Daemon requested a bond invoice via `AddBondInvoice`.
    #[serde(default)]
    pub needs_bond_invoice: bool,
    /// Daemon requested a bond payout invoice after a slash (terminal trade).
    #[serde(default)]
    pub needs_bond_payout: bool,
    /// Sats amount of the slashed-bond payout claim (`BondPayoutRequest.order.amount`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bond_payout_amount_sats: Option<i64>,
    /// True once the daemon acknowledged our bond payout invoice (`BondInvoiceAccepted`).
    #[serde(default)]
    pub bond_payout_accepted: bool,
    /// True once the daemon confirmed final settlement of our slashed-bond payout
    /// (`BondPayoutCompleted`). Distinct from `bond_payout_accepted` so Phase 4.5
    /// LND retry exhaustion re-prompts (`AddBondInvoice`) remain monitored.
    #[serde(default)]
    pub bond_payout_completed: bool,
    /// Unix timestamp when this trade first entered a terminal status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_at: Option<i64>,
    /// Inline counterparty reputation snapshot delivered on match/take (`Peer.reputation`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counterparty_reputation: Option<CounterpartyReputation>,
    /// Anti-triangulation payer-account hash declared for this order (`DeclarePayer`/`PayerDeclared`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payer_declaration_hash: Option<String>,
    /// True if the local user (buyer) submitted `DeclarePayer` for this trade.
    #[serde(default)]
    pub payer_declared_by_me: bool,
    /// Aggregate payer history pushed by Mostro to the seller at `fiat-sent`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payer_history: Option<mostro_core::payer::PaymentHistory>,
    /// Cashu 2-of-3 escrow lock confirmation (`Action::CashuEscrowLocked`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cashu_escrow_locked: Option<bool>,
    /// Dedicated immutable storage for the locked 2-of-3 Cashu escrow token
    /// (`cashuA...`/`cashuB...`), persisted immediately post-swap before DM send.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cashu_escrow_token: Option<String>,
    /// Optional dedicated Cashu fee token (reserved for future TA-1f daemons).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cashu_fee_token: Option<String>,
    /// Free-form notes the user attached (not sent to the daemon).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Lower bound of the original range order fiat amount. None for fixed-amount orders.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_fiat: Option<f64>,
    /// Upper bound of the original range order fiat amount. None for fixed-amount orders.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_fiat: Option<f64>,
    /// Dispute ID assigned by the daemon. Set when a dispute is opened or restored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispute_id: Option<String>,
    /// Payment failure details from the daemon (retry count, interval, reason).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payment_failed_attempts: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payment_failed_retries_interval: Option<u32>,
    /// Classified payout failure reason from `mostro-core 0.18.0`
    /// (`"payee-unreachable"`, `"no-route"`, or `"unknown"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payment_failed_reason: Option<String>,
    /// Verifiable payout proof delivered on `PurchaseCompleted` (`mostro-core 0.18.0`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payout_proof: Option<PayoutProofRecord>,
    /// Whether this trade was opened in full privacy mode (identity key used as trade key).
    #[serde(default)]
    pub privacy_mode: bool,
    /// Whether the local user has already submitted a counterparty rating for this trade.
    #[serde(default)]
    pub rated: bool,
    /// Star score (1..=5) the local user submitted for the counterparty, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub my_rating: Option<u8>,
    /// Whether fiat has been marked as sent (for cooperative cancel UX).
    #[serde(default)]
    pub fiat_was_sent: bool,
    /// Whether the pending hold invoice is a bond invoice (vs trade escrow).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_bond_invoice: Option<bool>,
    /// Timestamp when the counterparty's bond was slashed (for payout deadline).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bond_slashed_at: Option<i64>,
    /// Computed payout claim deadline (slashed_at + claim_window_days * 86400).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bond_payout_deadline: Option<i64>,
    /// Phase 3.5 (F15): who initiated the cancel (User / Peer / Admin).
    ///
    /// Drives cleanup timing:
    /// - `User`-initiated cancels are deleted instantly (no slash expected
    ///   from a cancel the user themselves triggered).
    /// - `Admin`-initiated cancels with bonds enabled on the daemon get a
    ///   60-second grace window to receive trailing `BondSlashed` notices.
    /// - `Peer`-initiated (counterparty's cooperative cancel accepted by
    ///   us) behaves like `User` — instant cleanup.
    ///
    /// `None` for non-canceled trades or legacy records from before this
    /// field was added (cleanup falls back to the 30-day MAX_AGE_SECS
    /// sweep for those).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancel_initiator: Option<CancelInitiator>,
    /// Parent order ID for child orders created from range order NextTrade.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_order_id: Option<String>,
    /// Child order ID set on parent when a child is created via NextTrade.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_order_id: Option<String>,
    /// Next trade pubkey announced in a NextTrade payload (stored before sending).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_trade_pubkey: Option<String>,
    /// Next trade index announced in a NextTrade payload (stored before sending).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_trade_index: Option<u32>,
    /// Daemon pubkey (hex) that this trade belongs to. Empty for legacy trades.
    #[serde(default)]
    pub daemon_pubkey: String,
    /// Snapshot of the hosting daemon's relays captured at create/take/restore time
    /// so multi-daemon routing and switch-back work even for private/custom daemons.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub daemon_relays: Vec<String>,
    /// Order expiration timestamp (unix seconds). Populated from the NIP-69
    /// `expires_at` tag or computed from creation + expiration hours.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    /// In-flight maker pre-trade key rotation target pubkey/index so late ACKs
    /// past the 15s wait window are still picked up by the session monitor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_rotation_pubkey: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_rotation_index: Option<u32>,
    /// Cashu 2-of-3 escrow mint URL for Cashu-mode orders.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cashu_mint_url: Option<String>,
    /// Cashu `Action::CashuPmSignature` signature payloads delivered by Mostro.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cashu_pm_signatures: Vec<String>,
    /// Scruple (`XSL`) receive address (`xsl1p...` / `xsl1z...`) shared for settlement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scruple_receive_address: Option<String>,
    /// Scruple (`XSL`) L1 transaction ID (`64-hex`) submitted/verified for settlement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scruple_txid: Option<String>,
    /// Fixed book satoshi amount captured at create/take time for non-market
    /// orders (`order.amount_sats > 0` without range override). Distinguished
    /// from client-estimated `sats_amount` so `MOSTRO-078` exact-net validation
    /// only rejects fixed-price drift and never rejects live market quotes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fixed_price_sats: Option<i64>,
    /// Snapshot of the hosting daemon's `fee` rate captured at create/take time
    /// for offline/cross-daemon `MOSTRO-078` payout verification.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daemon_fee_rate: Option<f64>,
    /// Replacement buyer payout invoice submitted during `Settled`/`PaymentFailed`
    /// awaiting daemon `Action::InvoiceUpdated` confirmation before overwriting
    /// `my_payout_invoice`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_payout_invoice: Option<String>,
    /// Inline warning persisted when a daemon `Action::AddInvoice` quote drifts
    /// >15% on a market order or fails `MOSTRO-078` verification.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub add_invoice_drift_warning: Option<String>,
}

impl Trade {
    pub fn is_buyer(&self) -> bool {
        matches!(
            (self.kind.to_lowercase().as_str(), self.role),
            ("buy", TradeRole::Maker) | ("sell", TradeRole::Taker)
        )
    }

    pub fn is_seller(&self) -> bool {
        !self.is_buyer()
    }

    pub fn is_range_order(&self) -> bool {
        self.min_fiat.is_some() && self.max_fiat.is_some()
    }

    /// True when the daemon has already delivered the buyer's authoritative net
    /// payout satoshis (post split-fee deduction).
    pub fn has_authoritative_buyer_net_sats(&self) -> bool {
        self.buyer_net_sats.is_some_and(|s| s > 0)
    }

    /// Effective net satoshis the buyer should invoice and expect to receive.
    ///
    /// Uses daemon-provided `buyer_net_sats` verbatim when available (avoiding
    /// double fee deduction), and falls back to estimating net sats from gross
    /// `sats_amount` and `node_fee` only before the daemon quotes net sats.
    pub fn effective_buyer_payout_sats(&self, node_fee: Option<f64>) -> Option<u64> {
        if let Some(net) = self.buyer_net_sats.and_then(|s| u64::try_from(s).ok())
            && net > 0
        {
            return Some(net);
        }
        let gross = self
            .sats_amount
            .and_then(|s| u64::try_from(s).ok())
            .filter(|&s| s > 0)?;
        Some(super::flow::expected_buyer_net_sats(gross, node_fee))
    }

    /// Best satoshi figure for summary UI / CSV display: prefers gross order
    /// sats, falling back to role-specific quoted net/total sats for market-rate
    /// orders before `Action::Orders` enriches gross `sats_amount`.
    pub fn display_sats(&self) -> Option<i64> {
        self.sats_amount
            .filter(|&s| s > 0)
            .or_else(|| self.buyer_net_sats.filter(|&s| s > 0))
            .or_else(|| self.seller_total_sats.filter(|&s| s > 0))
    }

    /// Derive the canonical single-source-of-truth [`NextStep`] for this trade.
    pub fn next_step(&self, now_secs: i64, daemon_requires_payer_declaration: bool) -> NextStep {
        let phase = match self.status {
            TradeStatus::Pending => TradePhase::Pending,
            TradeStatus::WaitingBuyerInvoice => TradePhase::WaitingBuyerInvoice,
            TradeStatus::WaitingSellerToPay => TradePhase::WaitingSellerToPay,
            TradeStatus::WaitingBond => TradePhase::WaitingBond,
            TradeStatus::WaitingTakerBond => TradePhase::WaitingTakerBond,
            TradeStatus::WaitingMakerBond => TradePhase::WaitingMakerBond,
            TradeStatus::Active => TradePhase::Active,
            TradeStatus::FiatSent => TradePhase::FiatSent,
            TradeStatus::Settled => TradePhase::Settled,
            TradeStatus::Success => TradePhase::Success,
            TradeStatus::Canceled => TradePhase::Canceled,
            TradeStatus::CancelPending => TradePhase::CancelPending,
            TradeStatus::CooperativelyCanceled => TradePhase::CooperativelyCanceled,
            TradeStatus::CanceledByAdmin => TradePhase::CanceledByAdmin,
            TradeStatus::Expired => TradePhase::Expired,
            TradeStatus::Dispute => TradePhase::Dispute,
            TradeStatus::PaymentFailed => TradePhase::PaymentFailed,
        };
        let cancel_actor = self.cancel_initiator.map(|c| match c {
            CancelInitiator::User => CancelActor::User,
            CancelInitiator::Peer => CancelActor::Peer,
            CancelInitiator::Admin => CancelActor::Admin,
            CancelInitiator::Daemon => CancelActor::Daemon,
        });
        let bond_payout_expired = self.bond_payout_deadline.is_some_and(|dl| now_secs >= dl);
        let is_cashu_escrow = self
            .cashu_mint_url
            .as_deref()
            .is_some_and(|u| !u.trim().is_empty());
        let is_scruple = self.fiat_code.eq_ignore_ascii_case("XSL");

        derive_next_step(&NextStepInput {
            phase,
            is_buyer: self.is_buyer(),
            is_maker: self.role == TradeRole::Maker,
            is_cashu_escrow,
            cashu_escrow_locked: self.cashu_escrow_locked.unwrap_or(false),
            is_scruple,
            has_pending_hold_invoice: self.pending_hold_invoice.is_some(),
            needs_bond_payout: self.needs_bond_payout,
            bond_payout_accepted: self.bond_payout_accepted,
            bond_payout_expired,
            bond_payout_amount_sats: self.bond_payout_amount_sats,
            requires_payer_declaration: daemon_requires_payer_declaration,
            payer_declared_by_me: self.payer_declared_by_me,
            cancel_actor,
            fiat_was_sent: self.fiat_was_sent,
            rated: self.rated,
            payment_failed_reason: self.payment_failed_reason.clone(),
        })
    }

    /// Returns true if `order_id` is a local placeholder (not yet
    /// confirmed by the daemon with a real UUID). Bug #11 fix: used
    /// to guard outbound actions that require a real order_id.
    pub fn is_placeholder(&self) -> bool {
        self.order_id.starts_with("maker-")
            || self.order_id.starts_with("taker-")
            || self.order_id.starts_with("range-child-pending-")
    }

    /// True when this trade still has an active/unsettled slashed-bond payout
    /// claim within its claim window (including after `BondInvoiceAccepted`
    /// until `BondPayoutCompleted`, so Phase 4.5 retry re-prompts are never missed).
    pub fn has_unpaid_bond_claim(&self, now_secs: i64) -> bool {
        if !self.needs_bond_payout || self.bond_payout_completed {
            return false;
        }
        self.bond_payout_deadline
            .is_none_or(|dl| now_secs < dl)
    }

    /// True when this trade should remain subscribed & backfilled for incoming
    /// daemon DMs: all active trades plus terminal trades with unclaimed/unsettled
    /// bond payouts, pending counterparty rating, or within the 24h post-terminal
    /// grace window (so trailing `BondSlashed`, `AddBondInvoice`,
    /// `BondInvoiceAccepted`, `BondPayoutCompleted`, and `RateReceived` DMs are
    /// never dropped).
    pub fn needs_monitoring(&self, now_secs: i64) -> bool {
        if !self.status.is_terminal() {
            return true;
        }
        if self.has_unpaid_bond_claim(now_secs) {
            return true;
        }
        if self.status == TradeStatus::Success && !self.rated {
            return true;
        }
        let ref_ts = self.terminal_at.unwrap_or(self.updated_at);
        now_secs.saturating_sub(ref_ts) <= 24 * 3600
    }

    /// Context-aware monitoring check that also keeps every completed/canceled
    /// slice of a range order monitored while ANY sibling in its parent/child
    /// range chain is still non-terminal (so root `MakerRefund` and delayed
    /// child-slice slash `AddBondInvoice` DMs arriving when the range closes
    /// are never missed).
    pub fn needs_monitoring_in_list(&self, all_trades: &[Trade], now_secs: i64) -> bool {
        if self.needs_monitoring(now_secs) {
            return true;
        }
        is_in_active_range_chain(self, all_trades)
    }

    pub fn should_send_next_trade(&self) -> bool {
        if self.role != TradeRole::Maker {
            return false;
        }
        let (Some(min), Some(max)) = (self.min_fiat, self.max_fiat) else {
            return false;
        };
        let taken: f64 = self.fiat_amount.parse().unwrap_or(0.0);
        (max - taken) >= min
    }

    /// Build a new trade record from a take-action context.
    #[allow(clippy::too_many_arguments)]
    pub fn new_pending(
        order_id: String,
        d_tag: String,
        maker_pubkey: String,
        role: TradeRole,
        kind: String,
        fiat_amount: String,
        fiat_code: String,
        sats_amount: Option<i64>,
        premium: f64,
        payment_methods: Vec<String>,
        trade_index: Option<u32>,
    ) -> Self {
        let now = crate::platform::timestamp::now_secs() as i64;
        Self {
            order_id,
            d_tag,
            maker_pubkey,
            my_trade_pubkey: None,
            counterparty_pubkey: None,
            solver_pubkey: None,
            last_request_id: None,
            role,
            kind,
            fiat_amount,
            fiat_code,
            sats_amount,
            buyer_net_sats: None,
            seller_total_sats: None,
            premium,
            payment_methods,
            status: TradeStatus::Pending,
            created_at: now,
            updated_at: now,
            trade_index,
            pending_hold_invoice: None,
            my_payout_invoice: None,
            needs_bond_invoice: false,
            needs_bond_payout: false,
            bond_payout_amount_sats: None,
            bond_payout_accepted: false,
            bond_payout_completed: false,
            terminal_at: None,
            counterparty_reputation: None,
            payer_declaration_hash: None,
            payer_declared_by_me: false,
            payer_history: None,
            cashu_escrow_locked: None,
            cashu_escrow_token: None,
            cashu_fee_token: None,
            note: None,
            min_fiat: None,
            max_fiat: None,
            dispute_id: None,
            payment_failed_attempts: None,
            payment_failed_retries_interval: None,
            payment_failed_reason: None,
            payout_proof: None,
            privacy_mode: super::keys::is_privacy_mode(),
            rated: false,
            my_rating: None,
            fiat_was_sent: false,
            is_bond_invoice: None,
            bond_slashed_at: None,
            bond_payout_deadline: None,
            cancel_initiator: None,
            parent_order_id: None,
            child_order_id: None,
            next_trade_pubkey: None,
            next_trade_index: None,
            daemon_pubkey: super::node_config::try_get()
                .map(|c| c.pubkey)
                .unwrap_or_default(),
            daemon_relays: super::node_config::try_get()
                .map(|c| c.relays)
                .unwrap_or_default(),
            expires_at: None,
            pending_rotation_pubkey: None,
            pending_rotation_index: None,
            cashu_mint_url: None,
            cashu_pm_signatures: Vec::new(),
            scruple_receive_address: None,
            scruple_txid: None,
            fixed_price_sats: None,
            daemon_fee_rate: None,
            pending_payout_invoice: None,
            add_invoice_drift_warning: None,
        }
    }

    /// Build a new trade record with explicit timestamps. Used by tests
    /// and by callers that have already obtained a timestamp.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub fn new_pending_at(
        now: i64,
        order_id: String,
        d_tag: String,
        maker_pubkey: String,
        role: TradeRole,
        kind: String,
        fiat_amount: String,
        fiat_code: String,
        sats_amount: Option<i64>,
        premium: f64,
        payment_methods: Vec<String>,
        trade_index: Option<u32>,
    ) -> Self {
        Self {
            order_id,
            d_tag,
            maker_pubkey,
            my_trade_pubkey: None,
            counterparty_pubkey: None,
            solver_pubkey: None,
            last_request_id: None,
            role,
            kind,
            fiat_amount,
            fiat_code,
            sats_amount,
            buyer_net_sats: None,
            seller_total_sats: None,
            premium,
            payment_methods,
            status: TradeStatus::Pending,
            created_at: now,
            updated_at: now,
            trade_index,
            pending_hold_invoice: None,
            my_payout_invoice: None,
            needs_bond_invoice: false,
            needs_bond_payout: false,
            bond_payout_amount_sats: None,
            bond_payout_accepted: false,
            bond_payout_completed: false,
            terminal_at: None,
            counterparty_reputation: None,
            payer_declaration_hash: None,
            payer_declared_by_me: false,
            payer_history: None,
            cashu_escrow_locked: None,
            cashu_escrow_token: None,
            cashu_fee_token: None,
            note: None,
            min_fiat: None,
            max_fiat: None,
            dispute_id: None,
            payment_failed_attempts: None,
            payment_failed_retries_interval: None,
            payment_failed_reason: None,
            payout_proof: None,
            privacy_mode: false,
            rated: false,
            my_rating: None,
            fiat_was_sent: false,
            is_bond_invoice: None,
            bond_slashed_at: None,
            bond_payout_deadline: None,
            cancel_initiator: None,
            parent_order_id: None,
            child_order_id: None,
            next_trade_pubkey: None,
            next_trade_index: None,
            daemon_pubkey: String::new(),
            daemon_relays: Vec::new(),
            expires_at: None,
            pending_rotation_pubkey: None,
            pending_rotation_index: None,
            cashu_mint_url: None,
            cashu_pm_signatures: Vec::new(),
            scruple_receive_address: None,
            scruple_txid: None,
            fixed_price_sats: None,
            daemon_fee_rate: None,
            pending_payout_invoice: None,
            add_invoice_drift_warning: None,
        }
    }
}

/// Bump the `updated_at` and set a new status. Returns the mutated clone.
///
/// Enforces kind- and role-aware monotonicity: terminal statuses block all
/// transitions (except cooperative-cancel → dispute), and backward progress-rank
/// changes are silently ignored.
pub fn apply_status(trade: &Trade, new_status: TradeStatus) -> Trade {
    apply_status_with_recovery(trade, new_status, false)
}

/// Apply a status transition from an authenticated daemon DM.
///
/// When `allow_payment_failed_recovery` is `true` (strictly for DM
/// `Action::AddInvoice`, NEVER for public kind-38383 snapshots), allows
/// `Settled | Success → PaymentFailed` so a buyer whose payout exhausted
/// daemon retries (`mostro/src/app/release.rs:514-543`) is never stranded.
pub fn apply_status_with_recovery(
    trade: &Trade,
    new_status: TradeStatus,
    allow_payment_failed_recovery: bool,
) -> Trade {
    apply_status_with_options(trade, new_status, allow_payment_failed_recovery, false)
}

/// Apply a status transition for a specific authenticated daemon `Action`.
///
/// Permits:
/// - `Settled | Success → PaymentFailed` strictly for `Action::AddInvoice`
/// - `PaymentFailed → Settled` strictly for `Action::InvoiceUpdated`
pub fn apply_status_for_action(
    trade: &Trade,
    new_status: TradeStatus,
    action: &mostro_core::prelude::Action,
) -> Trade {
    let allow_payment_failed_recovery = *action == mostro_core::prelude::Action::AddInvoice;
    let allow_invoice_updated_recovery = *action == mostro_core::prelude::Action::InvoiceUpdated;
    apply_status_with_options(
        trade,
        new_status,
        allow_payment_failed_recovery,
        allow_invoice_updated_recovery,
    )
}

fn apply_status_with_options(
    trade: &Trade,
    new_status: TradeStatus,
    allow_payment_failed_recovery: bool,
    allow_invoice_updated_recovery: bool,
) -> Trade {
    let is_cashu_escrow = trade
        .cashu_mint_url
        .as_deref()
        .is_some_and(|u| !u.trim().is_empty());
    if !is_status_transition_allowed_for_trade_with_flags(
        trade.role,
        &trade.kind,
        &trade.status,
        &new_status,
        StatusTransitionOptions {
            allow_payment_failed_recovery,
            allow_invoice_updated_recovery,
            is_cashu_escrow,
        },
    ) {
        return trade.clone();
    }
    let mut t = trade.clone();
    let now = crate::platform::timestamp::now_secs() as i64;
    t.status = new_status;
    t.updated_at = now;
    if new_status.is_terminal() {
        if t.terminal_at.is_none() {
            t.terminal_at = Some(now);
        }
    } else if (allow_payment_failed_recovery && new_status == TradeStatus::PaymentFailed)
        || (allow_invoice_updated_recovery && new_status == TradeStatus::Settled)
    {
        t.terminal_at = None;
    }
    t
}

/// Kind- and role-aware monotonicity check without special DM-action recovery flags.
pub fn is_status_transition_allowed_for_trade(
    role: TradeRole,
    order_kind: &str,
    current: &TradeStatus,
    new_status: &TradeStatus,
) -> bool {
    is_status_transition_allowed_for_trade_with_options(
        role,
        order_kind,
        current,
        new_status,
        false,
        false,
    )
}

/// Kind- and role-aware monotonicity check (with optional post-retry DM
/// `Action::AddInvoice` `Settled | Success → PaymentFailed` recovery).
pub fn is_status_transition_allowed_for_trade_with_recovery(
    role: TradeRole,
    order_kind: &str,
    current: &TradeStatus,
    new_status: &TradeStatus,
    allow_payment_failed_recovery: bool,
) -> bool {
    is_status_transition_allowed_for_trade_with_options(
        role,
        order_kind,
        current,
        new_status,
        allow_payment_failed_recovery,
        false,
    )
}

/// Optional context flags governing protocol-specific recovery transitions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StatusTransitionOptions {
    /// Permit `Settled | Success → PaymentFailed` (strictly for post-retry DM
    /// `Action::AddInvoice`).
    pub allow_payment_failed_recovery: bool,
    /// Permit `PaymentFailed → Settled` (strictly for `Action::InvoiceUpdated`
    /// or multi-device sync where the newer snapshot is `Settled` with cleared
    /// `payment_failed_*`).
    pub allow_invoice_updated_recovery: bool,
    /// Trade uses Cashu 2-of-3 escrow (`cashu_mint_url.is_some()`), where
    /// Track B/D admits `Settled → Dispute` until escrow spend finalizes `Success`.
    pub is_cashu_escrow: bool,
}

/// Full kind- and role-aware state-machine transition guard.
///
/// Explicitly enforces non-linear invariants that rank-only ordering gets wrong:
/// - `Dispute` can NEVER regress to `FiatSent`, `Active`, `CancelPending`, or waiting states.
/// - `PaymentFailed` can ONLY move to `Settled` via explicit `Action::InvoiceUpdated`
///   (`allow_invoice_updated_recovery = true`), or to terminal resolution states.
/// - `Settled` can NEVER regress to `CancelPending`, and can only move to `Dispute`
///   on Cashu 2-of-3 escrow trades (`is_cashu_escrow = true`, Track B/D).
/// - Empty `order_kind` allows either waiting-phase order until Stage 2 populates kind.
pub fn is_status_transition_allowed_for_trade_with_options(
    role: TradeRole,
    order_kind: &str,
    current: &TradeStatus,
    new_status: &TradeStatus,
    allow_payment_failed_recovery: bool,
    allow_invoice_updated_recovery: bool,
) -> bool {
    is_status_transition_allowed_for_trade_with_flags(
        role,
        order_kind,
        current,
        new_status,
        StatusTransitionOptions {
            allow_payment_failed_recovery,
            allow_invoice_updated_recovery,
            is_cashu_escrow: false,
        },
    )
}

/// Full kind-, role-, and rail-aware state-machine transition guard.
pub fn is_status_transition_allowed_for_trade_with_flags(
    role: TradeRole,
    order_kind: &str,
    current: &TradeStatus,
    new_status: &TradeStatus,
    opts: StatusTransitionOptions,
) -> bool {
    if current == new_status {
        return true;
    }
    if opts.allow_payment_failed_recovery
        && matches!(current, TradeStatus::Settled | TradeStatus::Success)
        && matches!(new_status, TradeStatus::PaymentFailed)
    {
        return true;
    }
    if opts.allow_invoice_updated_recovery
        && matches!(current, TradeStatus::PaymentFailed)
        && matches!(new_status, TradeStatus::Settled)
    {
        return true;
    }
    // Cashu Track B/D: in 2-of-3 Cashu escrow mode, a party may open a dispute
    // from `Settled` (`SettledHoldInvoice`) before the escrow proofs are spent.
    if opts.is_cashu_escrow
        && matches!(current, TradeStatus::Settled)
        && matches!(new_status, TradeStatus::Dispute)
    {
        return true;
    }
    if role == TradeRole::Maker
        && matches!(new_status, TradeStatus::Pending)
        && matches!(
            current,
            TradeStatus::WaitingBond
                | TradeStatus::WaitingMakerBond
                | TradeStatus::WaitingTakerBond
                | TradeStatus::WaitingBuyerInvoice
                | TradeStatus::WaitingSellerToPay
        )
    {
        return true;
    }
    if current.is_terminal() {
        return false;
    }
    // Once a dispute is open, late `FiatSentOk` / `CancelPending` / `Active` DMs
    // must NEVER drag the trade out of `Dispute`. Only settlement, payout,
    // payment-failure, or terminal cancel/expire outcomes can leave `Dispute`.
    if matches!(current, TradeStatus::Dispute) {
        return matches!(
            new_status,
            TradeStatus::Settled
                | TradeStatus::Success
                | TradeStatus::PaymentFailed
                | TradeStatus::Canceled
                | TradeStatus::CooperativelyCanceled
                | TradeStatus::CanceledByAdmin
                | TradeStatus::Expired
        );
    }
    // `PaymentFailed` must NEVER be masked back to `Settled` by a stale/replayed
    // `HoldInvoicePaymentSettled`/`Released`/`AdminSettled` DM or kind-38383
    // snapshot — only explicit `Action::InvoiceUpdated` (handled above) or
    // terminal outcomes may leave `PaymentFailed`.
    if matches!(current, TradeStatus::PaymentFailed) {
        return matches!(
            new_status,
            TradeStatus::Success
                | TradeStatus::Canceled
                | TradeStatus::CooperativelyCanceled
                | TradeStatus::CanceledByAdmin
                | TradeStatus::Expired
        );
    }
    // Never allow out-of-order `Dispute` (non-Cashu) or `CancelPending` DMs to
    // regress a trade that has already reached `Settled`.
    if matches!(current, TradeStatus::Settled)
        && matches!(new_status, TradeStatus::Dispute | TradeStatus::CancelPending)
    {
        return false;
    }
    if new_status.progress_rank_for_kind(order_kind) < current.progress_rank_for_kind(order_kind)
        && !matches!(
            new_status,
            TradeStatus::Dispute
                | TradeStatus::CancelPending
                | TradeStatus::PaymentFailed
                | TradeStatus::CooperativelyCanceled
                | TradeStatus::CanceledByAdmin
        )
    {
        return false;
    }
    true
}

/// Role-aware monotonicity check: extends [`is_status_transition_allowed`] with
/// the legitimate maker pre-Active book republish / post-maker-bond transition
/// back to `Pending` (`Action::NewOrder(status = Pending)`).
pub fn is_status_transition_allowed_for_role(
    role: TradeRole,
    current: &TradeStatus,
    new_status: &TradeStatus,
) -> bool {
    if role == TradeRole::Maker
        && matches!(new_status, TradeStatus::Pending)
        && matches!(
            current,
            TradeStatus::WaitingBond
                | TradeStatus::WaitingMakerBond
                | TradeStatus::WaitingTakerBond
                | TradeStatus::WaitingBuyerInvoice
                | TradeStatus::WaitingSellerToPay
        )
    {
        return true;
    }
    is_status_transition_allowed(current, new_status)
}

/// Pure monotonicity predicate — no platform/timestamp dependency.
///
/// Extracted so callers (e.g. `apply_mostro_action`) can check whether a
/// transition would be allowed WITHOUT calling `apply_status` (which would
/// invoke `timestamp::now_secs` and break tests that run with the `web`
/// feature on a non-wasm target).
///
/// Returns `true` if `apply_status(trade, new_status)` would actually
/// change the trade's status; `false` if it would return the trade
/// unchanged (terminal block or backwards-rank regression).
///
/// `CooperativelyCanceled` is strictly terminal (matching the daemon's
/// `dispute_action`, which forbids disputing a cooperatively canceled order).
pub fn is_status_transition_allowed(
    current: &TradeStatus,
    new_status: &TradeStatus,
) -> bool {
    is_status_transition_allowed_for_trade_with_options(
        TradeRole::Taker,
        "",
        current,
        new_status,
        false,
        false,
    )
}

/// Set a new status with an explicit timestamp. Pure logic, no platform
/// dependency — used by tests and by callers that already have a timestamp.
#[cfg(test)]
pub fn apply_status_at(trade: &Trade, new_status: TradeStatus, now: i64) -> Trade {
    let mut t = trade.clone();
    t.status = new_status;
    t.updated_at = now;
    t
}

const TRADE_REGISTRY_CAP: usize = 512;

/// Global reactive list of all trades (for whole-list views & NIP-78 sync).
pub static TRADES: GlobalSignal<Vec<Trade>> = Signal::global(Vec::new);

/// O(1) per-trade reactive registry keyed by `order_id` so `MostroTradeDetail`
/// and order-book status badges only re-render when their own `order_id` changes.
pub static TRADE_REGISTRY: GlobalEntityStore<String, Trade> =
    Global::new(|| EntityMap::new(TRADE_REGISTRY_CAP));

/// Monotonic list version bumped whenever [`TRADES`] / [`TRADE_REGISTRY`] changes.
pub static TRADES_LIST_VERSION: GlobalSignal<u64> = Signal::global(|| 0);

fn sync_trade_registry(list: &[Trade]) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let store = TRADE_REGISTRY.resolve();
    let existing_keys: std::collections::HashSet<String> =
        store.snapshot_entries().into_keys().collect();
    let mut live_keys = std::collections::HashSet::with_capacity(list.len());
    let mut changed = false;
    for trade in list {
        live_keys.insert(trade.order_id.clone());
        if store.peek_entry(&trade.order_id).as_ref() != Some(trade) {
            store.insert_entry(trade.order_id.clone(), trade.clone());
            changed = true;
        }
    }
    for stale in existing_keys.difference(&live_keys) {
        store.remove_entry(stale);
        changed = true;
    }
    if changed {
        let mut ver = TRADES_LIST_VERSION.write();
        *ver = ver.wrapping_add(1);
    }
}

/// O(1) reactively read a single trade by `order_id` without subscribing to
/// unrelated trade updates in [`TRADES`].
pub fn get_trade_tracked(order_id: &str) -> Option<Trade> {
    dioxus::core::Runtime::try_current()?;
    TRADE_REGISTRY.resolve().get_tracked(order_id)
}

fn encrypt_trades_cache_with_keys(
    trades: &[Trade],
    storage_keys: &nostr::key::Keys,
) -> Option<String> {
    let json = serde_json::to_string(trades).ok()?;
    let pk = storage_keys.public_key();
    let ct = nostr::nips::nip44::encrypt(
        storage_keys.secret_key(),
        &pk,
        &json,
        nostr::nips::nip44::Version::V2,
    )
    .ok()?;
    Some(format!("{TRADES_CIPHERTEXT_PREFIX}{ct}"))
}

fn decrypt_trades_cache_with_keys(
    raw: &str,
    storage_keys: &nostr::key::Keys,
    legacy_identity_keys: Option<&nostr::key::Keys>,
) -> Option<Vec<Trade>> {
    if let Some(ct) = raw.strip_prefix(TRADES_CIPHERTEXT_PREFIX) {
        let storage_pk = storage_keys.public_key();
        if let Ok(pt) = nostr::nips::nip44::decrypt(storage_keys.secret_key(), &storage_pk, ct)
            && let Ok(parsed) = serde_json::from_str(&pt)
        {
            return Some(parsed);
        }
        // Fallback for pre-fix caches written under epoch-bound `identity_keys`
        // when `identity_epoch > 0`.
        if let Some(id_keys) = legacy_identity_keys
            && id_keys.public_key() != storage_pk
        {
            let id_pk = id_keys.public_key();
            if let Ok(pt) = nostr::nips::nip44::decrypt(id_keys.secret_key(), &id_pk, ct) {
                return serde_json::from_str(&pt).ok();
            }
        }
        None
    } else {
        // One-time migration path for pre-Phase-8 plaintext cache entries.
        serde_json::from_str(raw).ok()
    }
}

/// Encrypt/decrypt local trade cache using the stable epoch-0 Mostro
/// `storage_keys` (failing closed when keys are absent — never writing
/// plaintext trade PII).
fn encrypt_trades_cache(trades: &[Trade]) -> Option<String> {
    let mostro_keys = super::keys::try_get()?;
    encrypt_trades_cache_with_keys(trades, &mostro_keys.storage_keys)
}

fn decrypt_trades_cache(raw: &str) -> Option<Vec<Trade>> {
    if raw.starts_with(TRADES_CIPHERTEXT_PREFIX) {
        let mostro_keys = super::keys::try_get()?;
        decrypt_trades_cache_with_keys(
            raw,
            &mostro_keys.storage_keys,
            Some(&mostro_keys.identity_keys),
        )
    } else {
        // One-time migration path for pre-Phase-8 plaintext cache entries.
        serde_json::from_str(raw).ok()
    }
}

/// Read from account-scoped encrypted local cache (migrating legacy plaintext once).
fn read_cache() -> Vec<Trade> {
    if let Some(scoped) = scoped_cache_key()
        && let Ok(raw) = storage::get::<String>(&scoped)
        && let Some(parsed) = decrypt_trades_cache(&raw)
    {
        return parsed;
    }
    if let Ok(raw) = storage::get::<String>(LEGACY_CACHE_KEY)
        && let Some(parsed) = decrypt_trades_cache(&raw)
    {
        // Migrate into encrypted account-scoped key and delete legacy plaintext.
        if write_cache(&parsed).is_ok() {
            let _ = storage::delete(LEGACY_CACHE_KEY);
        }
        return parsed;
    }
    Vec::new()
}

/// Persist a lightweight unencrypted boolean indicating whether the active
/// account has any non-terminal trades or unsettled slashed-bond claims so
/// Funding Key rotation guards work even before the lazy Mostro chunk mounts.
fn persist_has_blockers_summary(trades: &[Trade]) {
    let now = crate::platform::timestamp::now_secs() as i64;
    let blocked = trades
        .iter()
        .any(|t| !t.status.is_terminal() || t.has_unpaid_bond_claim(now));
    let pk = dioxus::core::Runtime::try_current()
        .and_then(|_| crate::stores::auth_store::get_pubkey());
    let key = nostrblue_core::lifecycle::mostro_storage_keys::has_blockers_key(pk.as_deref());
    let _ = storage::set(&key, &blocked);
}

fn write_cache(trades: &[Trade]) -> Result<(), String> {
    persist_has_blockers_summary(trades);
    let Some(scoped) = scoped_cache_key() else {
        // Unauthenticated / pre-login: keep in-memory only (fail closed).
        return Ok(());
    };
    let Some(ciphertext) = encrypt_trades_cache(trades) else {
        // Mostro keys not yet unlocked: keep in-memory only (fail closed, never plaintext).
        return Ok(());
    };
    storage::set(&scoped, &ciphertext).map_err(|e| format!("failed to cache trades: {e}"))
}

/// Synchronously load the cache into the global signal. Call this at app
/// init for instant trade list availability.
pub fn init_from_cache() {
    if TRADES.peek().is_empty() {
        let cached = read_cache();
        if !cached.is_empty() {
            persist_has_blockers_summary(&cached);
            sync_trade_registry(&cached);
            *TRADES.write() = cached;
        }
    }
}

/// Look up a trade by its `order_id`. Returns `None` if no such trade.
pub fn find_by_order_id(order_id: &str) -> Option<Trade> {
    TRADES.read().iter().find(|t| t.order_id == order_id).cloned()
}

/// Return all trades that are not in a terminal state (Success, Canceled, Expired).
pub fn active_trades() -> Vec<Trade> {
    TRADES.read().iter().filter(|t| !t.status.is_terminal()).cloned().collect()
}

/// Return active trades for the currently configured daemon.
/// Legacy trades (empty daemon_pubkey) are always included.
pub fn active_trades_for_daemon() -> Vec<Trade> {
    let daemon_pk = super::node_config::try_get().map(|c| c.pubkey).unwrap_or_default();
    TRADES.read().iter().filter(|t| {
        !t.status.is_terminal() && (t.daemon_pubkey.is_empty() || t.daemon_pubkey == daemon_pk)
    }).cloned().collect()
}

/// True when `trade` participates in a parent/child range order chain that
/// still has at least one non-terminal sibling. Pure & cycle-safe.
pub fn is_in_active_range_chain(trade: &Trade, all_trades: &[Trade]) -> bool {
    if trade.parent_order_id.is_none() && trade.child_order_id.is_none() {
        return false;
    }
    let mut visited = std::collections::HashSet::new();
    let mut stack = vec![trade.order_id.as_str()];
    while let Some(id) = stack.pop() {
        if !visited.insert(id) {
            continue;
        }
        if let Some(node) = all_trades.iter().find(|t| t.order_id == id) {
            if !node.status.is_terminal() {
                return true;
            }
            if let Some(ref p) = node.parent_order_id {
                stack.push(p.as_str());
            }
            if let Some(ref c) = node.child_order_id {
                stack.push(c.as_str());
            }
        }
        for other in all_trades {
            if other.parent_order_id.as_deref() == Some(id)
                || other.child_order_id.as_deref() == Some(id)
            {
                stack.push(other.order_id.as_str());
            }
        }
    }
    false
}

/// Return all trades across ALL daemons.
pub fn all_trades() -> Vec<Trade> {
    TRADES.read().clone()
}

/// Return all trades across ALL daemons that should remain subscribed/backfilled.
pub fn monitored_trades_all_daemons() -> Vec<Trade> {
    let now = crate::platform::timestamp::now_secs() as i64;
    let all = TRADES.read().clone();
    all.iter()
        .filter(|t| t.needs_monitoring_in_list(&all, now))
        .cloned()
        .collect()
}

/// Return all trades for the currently configured daemon (including terminal).
/// Legacy trades (empty daemon_pubkey) are always included.
pub fn all_trades_for_daemon() -> Vec<Trade> {
    let daemon_pk = super::node_config::try_get().map(|c| c.pubkey).unwrap_or_default();
    TRADES.read().iter().filter(|t| {
        t.daemon_pubkey.is_empty() || t.daemon_pubkey == daemon_pk
    }).cloned().collect()
}

/// Add or update a trade. Upserts by **(order_id, role)**, falling back to
/// `(trade_index, role)` or `(my_trade_pubkey, role)` for placeholder-to-UUID
/// migration.
///
/// **Role-scoping is load-bearing:** a single user can only legitimately be
/// EITHER maker OR taker for a given order (a self-take is blocked in
/// `take_order`). Previously upsert matched on `order_id` alone, so a taker
/// record (from a self-take) silently overwrote the maker record —
/// destroying the maker's handle and making the order vanish from My Trades.
/// Requiring the role to match means a maker and taker record for the same
/// order coexist as distinct entries instead of one clobbering the other.
///
/// The change is reflected in the global signal and the local cache
/// immediately. The NIP-78 publish happens separately via [`publish`].
/// Pure helper for [`upsert`] (unit-testable without a Dioxus runtime).
///
/// Matching rules (in priority order):
/// 1. Exact `order_id` match for non-placeholder UUIDs — guarantees zero
///    duplicate UUID rows (including Restore Stage 1 `Taker` skeleton → Stage 2
///    `Maker` enrichment).
/// 2. Exact `order_id` match for placeholders.
/// 3. Placeholder → UUID migration:
///    - In privacy mode (shared identity pubkey / `trade_index == Some(0)`),
///      ONLY match an existing placeholder via `last_request_id` (never by
///      shared `my_trade_pubkey` or `trade_index == 0`, which would overwrite
///      an unrelated concurrent trade).
///    - In normal mode (unique per-trade derived key + index >= 1), match an
///      existing placeholder by `(trade_index, role)` or `(my_trade_pubkey, role)`.
pub fn upsert_in_vec(list: &mut Vec<Trade>, trade: Trade) {
    let exact_idx = list.iter().position(|t| {
        if !trade.is_placeholder() && !t.is_placeholder() {
            t.order_id == trade.order_id
        } else {
            t.order_id == trade.order_id && t.role == trade.role
        }
    });

    if let Some(idx) = exact_idx {
        list[idx] = trade;
        return;
    }

    let placeholder_idx = list.iter().position(|t| {
        if !t.is_placeholder() && !trade.is_placeholder() {
            return false;
        }
        if t.role != trade.role {
            return false;
        }
        let either_privacy =
            trade.privacy_mode || t.privacy_mode || trade.trade_index == Some(0) || t.trade_index == Some(0);
        if either_privacy {
            trade.last_request_id.is_some() && t.last_request_id == trade.last_request_id
        } else {
            (trade.trade_index.is_some_and(|i| i > 0) && t.trade_index == trade.trade_index)
                || (trade.my_trade_pubkey.is_some() && t.my_trade_pubkey == trade.my_trade_pubkey)
        }
    });

    if let Some(idx) = placeholder_idx {
        list[idx] = trade;
    } else {
        list.push(trade);
    }
}

/// Add or update a trade in the global signal and local cache.
pub fn upsert(trade: Trade) {
    let mut list = TRADES.write();
    upsert_in_vec(&mut list, trade);
    let snapshot = list.clone();
    drop(list);
    sync_trade_registry(&snapshot);
    let _ = write_cache(&snapshot);
}

/// Remove a trade by `order_id`. No-op if not found.
pub fn remove(order_id: &str) {
    let mut list = TRADES.write();
    list.retain(|t| t.order_id != order_id);
    let snapshot = list.clone();
    drop(list);
    sync_trade_registry(&snapshot);
    let _ = write_cache(&snapshot);
}

/// Atomically replace the trade list in memory (`TRADES`, `TRADE_REGISTRY`,
/// `TRADES_LIST_VERSION`) and persist to encrypted local cache.
///
/// Always use this (never bare `*TRADES.write() = ...`) so O(1) per-order
/// `TRADE_REGISTRY` readers and versioned memos stay strictly in sync.
pub fn replace_all_trades(trades: Vec<Trade>) {
    if dioxus::core::Runtime::try_current().is_some() {
        sync_trade_registry(&trades);
        *TRADES.write() = trades.clone();
    }
    let _ = write_cache(&trades);
}

/// Clear in-memory trade signals only (pure memory — safe on Web Vault lock
/// and `account_reset::reset_account_signals`).
pub fn clear_memory() {
    if dioxus::core::Runtime::try_current().is_some() {
        *TRADES.write() = Vec::new();
        TRADE_REGISTRY.resolve().clear_entries();
        *TRADES_LIST_VERSION.write() = 0;
    }
}

/// Wipe local encrypted cache for `account_pubkey` and clear in-memory signals.
/// Accepts `account_pubkey` explicitly because logout runs after `clear_auth()`.
pub fn clear_all_for_account(account_pubkey: Option<&str>) {
    if let Some(scoped) = scoped_cache_key_for(account_pubkey) {
        let _ = storage::delete(&scoped);
    }
    let _ = storage::delete(LEGACY_CACHE_KEY);
    let blockers_key =
        nostrblue_core::lifecycle::mostro_storage_keys::has_blockers_key(account_pubkey);
    let _ = storage::delete(&blockers_key);
    let _ = storage::delete(nostrblue_core::lifecycle::mostro_storage_keys::LEGACY_HAS_BLOCKERS);
    clear_pending_next_trades_for_account(account_pubkey);
    clear_memory();
}

/// Persisted metadata binding a range-order parent to its allocated child
/// `NextTrade` key across retries and restarts (`H19`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingNextTradeEntry {
    pub parent_order_id: String,
    pub parent_privacy_mode: bool,
    pub child_trade_index: u32,
    pub child_trade_pubkey: String,
    pub provisional_order_id: String,
}

fn active_pending_next_trades_key(account_pubkey: Option<&str>) -> String {
    let resolved = account_pubkey
        .map(str::to_string)
        .or_else(|| dioxus::core::Runtime::try_current().and_then(|_| auth_store::get_pubkey()));
    nostrblue_core::lifecycle::mostro_storage_keys::pending_next_trades_key(resolved.as_deref())
}

fn read_pending_next_trades(account_pubkey: Option<&str>) -> Vec<PendingNextTradeEntry> {
    let key = active_pending_next_trades_key(account_pubkey);
    storage::get::<String>(&key)
        .ok()
        .and_then(|raw| {
            crate::stores::private_app_data::decrypt_from_self_or_legacy::<
                Vec<PendingNextTradeEntry>,
            >(&raw)
            .ok()
        })
        .unwrap_or_default()
}

fn write_pending_next_trades(account_pubkey: Option<&str>, entries: &[PendingNextTradeEntry]) {
    let key = active_pending_next_trades_key(account_pubkey);
    if entries.is_empty() {
        let _ = storage::delete(&key);
        return;
    }
    if let Ok(ct) = crate::stores::private_app_data::encrypt_json_to_self(entries) {
        let _ = storage::set(&key, &ct);
    }
}

pub fn record_pending_next_trade(entry: PendingNextTradeEntry) {
    let mut entries = read_pending_next_trades(None);
    entries.retain(|e| {
        e.parent_order_id != entry.parent_order_id
            && e.child_trade_index != entry.child_trade_index
    });
    entries.push(entry);
    write_pending_next_trades(None, &entries);
}

pub fn lookup_pending_next_trade_for_parent(parent_order_id: &str) -> Option<PendingNextTradeEntry> {
    read_pending_next_trades(None)
        .into_iter()
        .find(|e| e.parent_order_id == parent_order_id)
}

pub fn take_pending_next_trade_by_index(child_trade_index: u32) -> Option<PendingNextTradeEntry> {
    let mut entries = read_pending_next_trades(None);
    let pos = entries
        .iter()
        .position(|e| e.child_trade_index == child_trade_index)?;
    let removed = entries.remove(pos);
    write_pending_next_trades(None, &entries);
    Some(removed)
}

pub fn clear_pending_next_trades_for_account(account_pubkey: Option<&str>) {
    let key = active_pending_next_trades_key(account_pubkey);
    let _ = storage::delete(&key);
    let _ = storage::delete(
        nostrblue_core::lifecycle::mostro_storage_keys::LEGACY_PENDING_NEXT_TRADES,
    );
}

/// C6 / H19: insert (or reuse an existing) placeholder trade for the next slice
/// of a range order.
///
/// When a maker sends `Action::Release` or `Action::FiatSent` with a
/// `Payload::NextTrade(pubkey, idx)` payload on a range order, the daemon
/// creates a child order and sends a `NewOrder` ACK addressed to that
/// next-trade pubkey. Reusing an existing placeholder for the same
/// `(next_trade_index, next_trade_pubkey)` guarantees retries never create
/// duplicate provisional rows (`H19`).
pub fn insert_range_child_placeholder(
    parent: &Trade,
    next_trade_pubkey: String,
    next_trade_index: u32,
) -> String {
    // P2-44: range-child `NextTrade` pubkeys are not immediately added to the
    // daemon's `SpamGate::known` cache until the next periodic DB refresh (~60s).
    super::node_config::mark_trade_pubkey_needs_first_contact_pow(&next_trade_pubkey);
    if dioxus::core::Runtime::try_current().is_some()
        && let Some(existing) = TRADES.peek().iter().find(|t| {
            t.order_id.starts_with("range-child-pending-")
                && (t.trade_index == Some(next_trade_index)
                    || t.my_trade_pubkey
                        .as_deref()
                        .is_some_and(|pk| pk.eq_ignore_ascii_case(&next_trade_pubkey)))
        })
    {
        record_pending_next_trade(PendingNextTradeEntry {
            parent_order_id: parent.order_id.clone(),
            parent_privacy_mode: parent.privacy_mode,
            child_trade_index: next_trade_index,
            child_trade_pubkey: next_trade_pubkey,
            provisional_order_id: existing.order_id.clone(),
        });
        return existing.order_id.clone();
    }
    let placeholder_id = format!("range-child-pending-{}", uuid::Uuid::new_v4());
    let now = crate::platform::timestamp::now_secs() as i64;
    let placeholder = Trade {
        order_id: placeholder_id.clone(),
        d_tag: String::new(),
        maker_pubkey: parent.maker_pubkey.clone(),
        my_trade_pubkey: Some(next_trade_pubkey.clone()),
        counterparty_pubkey: None,
        solver_pubkey: None,
        last_request_id: None,
        role: TradeRole::Maker,
        kind: parent.kind.clone(),
        fiat_amount: String::new(),
        fiat_code: parent.fiat_code.clone(),
        sats_amount: None,
        buyer_net_sats: None,
        seller_total_sats: None,
        premium: parent.premium,
        payment_methods: parent.payment_methods.clone(),
        status: TradeStatus::Pending,
        created_at: now,
        updated_at: now,
        trade_index: Some(next_trade_index),
        pending_hold_invoice: None,
        my_payout_invoice: None,
        needs_bond_invoice: false,
        needs_bond_payout: false,
        bond_payout_amount_sats: None,
        bond_payout_accepted: false,
        bond_payout_completed: false,
        terminal_at: None,
        counterparty_reputation: None,
        payer_declaration_hash: None,
        payer_declared_by_me: false,
        payer_history: None,
        cashu_escrow_locked: None,
        cashu_escrow_token: None,
        cashu_fee_token: None,
        note: None,
        min_fiat: parent.min_fiat,
        max_fiat: parent.max_fiat,
        dispute_id: None,
        payment_failed_attempts: None,
        payment_failed_retries_interval: None,
        payment_failed_reason: None,
        payout_proof: None,
        privacy_mode: parent.privacy_mode,
        rated: false,
        my_rating: None,
        fiat_was_sent: false,
        is_bond_invoice: None,
        bond_slashed_at: None,
        bond_payout_deadline: None,
        cancel_initiator: None,
        parent_order_id: Some(parent.order_id.clone()),
        child_order_id: None,
        next_trade_pubkey: None,
        next_trade_index: None,
        daemon_pubkey: parent.daemon_pubkey.clone(),
        daemon_relays: parent.daemon_relays.clone(),
        expires_at: None,
        pending_rotation_pubkey: None,
        pending_rotation_index: None,
        cashu_mint_url: parent.cashu_mint_url.clone(),
        cashu_pm_signatures: Vec::new(),
        scruple_receive_address: parent.scruple_receive_address.clone(),
        scruple_txid: None,
        fixed_price_sats: None,
        daemon_fee_rate: parent.daemon_fee_rate,
        pending_payout_invoice: None,
        add_invoice_drift_warning: None,
    };
    log::info!(
        "C6: inserting range-child placeholder for parent {} (next_trade_pubkey={}, idx={})",
        parent.order_id,
        placeholder.my_trade_pubkey.as_deref().unwrap_or("?"),
        next_trade_index,
    );
    record_pending_next_trade(PendingNextTradeEntry {
        parent_order_id: parent.order_id.clone(),
        parent_privacy_mode: parent.privacy_mode,
        child_trade_index: next_trade_index,
        child_trade_pubkey: next_trade_pubkey,
        provisional_order_id: placeholder_id.clone(),
    });
    upsert(placeholder);
    placeholder_id
}

/// Verify a NIP-78 event is a valid trades record owned by the user.
///
/// Persist the current trade list locally and enqueue a debounced save of the
/// unified encrypted `MostroPrefsBlob` (`nostr.blue/p2p`).
///
/// Consolidating onto `MostroPrefsBlob` eliminates redundant legacy NIP-78
/// standalone publishes and external-signer popup storms while keeping all
/// Mostro state (settings, node config, recent trades, creation ledger)
/// encrypted via the local Mostro identity key.
pub async fn publish() -> Result<(), String> {
    let list = TRADES.read().clone();
    write_cache(&list)?;

    if !auth_store::is_authenticated() {
        return Ok(());
    }
    if super::keys::try_get().is_none() {
        log::debug!("Skipping MostroPrefsBlob enqueue (Mostro keys not initialized)");
        return Ok(());
    }

    if let Some(port) = nostrblue_core::lifecycle::mostro_host_port() {
        port.enqueue_mostro_prefs().await;
    }
    Ok(())
}


#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn default_test_trade(status: TradeStatus) -> Trade {
        Trade {
            order_id: "test-order-123".to_string(),
            d_tag: "test-order-123".to_string(),
            maker_pubkey: "maker".to_string(),
            my_trade_pubkey: None,
            counterparty_pubkey: None,
            solver_pubkey: None,
            last_request_id: None,
            role: TradeRole::Taker,
            kind: "sell".to_string(),
            fiat_amount: "100".to_string(),
            fiat_code: "USD".to_string(),
            sats_amount: Some(50_000),
            buyer_net_sats: None,
            seller_total_sats: None,
            premium: 0.0,
            payment_methods: vec![],
            status,
            created_at: 1_700_000_000,
            updated_at: 1_700_000_000,
            trade_index: Some(0),
            pending_hold_invoice: None,
            my_payout_invoice: None,
            needs_bond_invoice: false,
            needs_bond_payout: false,
            bond_payout_amount_sats: None,
            bond_payout_accepted: false,
            bond_payout_completed: false,
            terminal_at: None,
            counterparty_reputation: None,
            payer_declaration_hash: None,
            payer_declared_by_me: false,
            payer_history: None,
            cashu_escrow_locked: None,
            cashu_escrow_token: None,
            cashu_fee_token: None,
            note: None,
            min_fiat: None,
            max_fiat: None,
            dispute_id: None,
            payment_failed_attempts: None,
            payment_failed_retries_interval: None,
            payment_failed_reason: None,
            payout_proof: None,
            privacy_mode: false,
            rated: false,
            my_rating: None,
            fiat_was_sent: false,
            is_bond_invoice: None,
            bond_slashed_at: None,
            bond_payout_deadline: None,
            cancel_initiator: None,
            parent_order_id: None,
            child_order_id: None,
            next_trade_pubkey: None,
            next_trade_index: None,
            daemon_pubkey: String::new(),
            daemon_relays: Vec::new(),
            expires_at: None,
            pending_rotation_pubkey: None,
            pending_rotation_index: None,
            cashu_mint_url: None,
            cashu_pm_signatures: Vec::new(),
            scruple_receive_address: None,
            scruple_txid: None,
            fixed_price_sats: None,
            daemon_fee_rate: None,
            pending_payout_invoice: None,
            add_invoice_drift_warning: None,
        }
    }

    #[test]
    fn test_d_tag_matches_convention() {
        assert!(TRADES_D_TAG.starts_with("nostr.blue/"));
        assert!(TRADES_D_TAG.ends_with("/trades"));
    }

    #[test]
    fn test_trades_version_is_positive() {
        const {
            assert!(TRADES_VERSION >= 1);
        }
    }

    #[test]
    fn test_trade_serde_roundtrip() {
        let trade = Trade {
            order_id: "abc-123".to_string(),
            d_tag: "order-xyz".to_string(),
            maker_pubkey: "makerhex".to_string(),
            my_trade_pubkey: None,
            counterparty_pubkey: Some("counterpartyhex".to_string()),
            solver_pubkey: None,
            last_request_id: None,
            role: TradeRole::Taker,
            kind: "sell".to_string(),
            fiat_amount: "100".to_string(),
            fiat_code: "EUR".to_string(),
            sats_amount: Some(150_000),
            buyer_net_sats: None,
            seller_total_sats: None,
            premium: 1.5,
            payment_methods: vec!["SEPA".to_string()],
            status: TradeStatus::Active,
            created_at: 1_700_000_000,
            updated_at: 1_700_000_500,
            trade_index: Some(0),
            pending_hold_invoice: None,
            my_payout_invoice: None,
            needs_bond_invoice: false,
            needs_bond_payout: false,
            bond_payout_amount_sats: None,
            bond_payout_accepted: false,
            bond_payout_completed: false,
            terminal_at: None,
            counterparty_reputation: None,
            payer_declaration_hash: None,
            payer_declared_by_me: false,
            payer_history: None,
            cashu_escrow_locked: None,
            cashu_escrow_token: None,
            cashu_fee_token: None,
            note: None,
            min_fiat: None,
            max_fiat: None,
            dispute_id: None,
            payment_failed_attempts: None,
            payment_failed_retries_interval: None,
            payment_failed_reason: None,
            payout_proof: None,
            privacy_mode: false,
            rated: false,
            my_rating: None,
            fiat_was_sent: false,
            is_bond_invoice: None,
            bond_slashed_at: None,
            bond_payout_deadline: None,
            cancel_initiator: None,
            parent_order_id: None,
            child_order_id: None,
            next_trade_pubkey: None,
            next_trade_index: None,
            daemon_pubkey: String::new(),
            daemon_relays: Vec::new(),
            expires_at: None,
            pending_rotation_pubkey: None,
            pending_rotation_index: None,
            cashu_mint_url: None,
            cashu_pm_signatures: Vec::new(),
            scruple_receive_address: None,
            scruple_txid: None,
            fixed_price_sats: None,
            daemon_fee_rate: None,
            pending_payout_invoice: None,
            add_invoice_drift_warning: None,
        };
        let json = serde_json::to_string(&trade).unwrap();
        let parsed: Trade = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.order_id, trade.order_id);
        assert_eq!(parsed.kind, trade.kind);
        assert_eq!(parsed.status, trade.status);
    }

    #[test]
    fn test_trade_vec_serde_roundtrip() {
        let trades = vec![
            Trade {
                order_id: "1".to_string(),
                d_tag: "d1".to_string(),
                maker_pubkey: "mk".to_string(),
                my_trade_pubkey: None,
                counterparty_pubkey: None,
            solver_pubkey: None,
            last_request_id: None,
                role: TradeRole::Maker,
                kind: "buy".to_string(),
                fiat_amount: "50".to_string(),
                fiat_code: "USD".to_string(),
                sats_amount: None,
                buyer_net_sats: None,
                seller_total_sats: None,
                premium: 0.0,
                payment_methods: vec![],
                status: TradeStatus::Pending,
                created_at: 1_700_000_000,
                updated_at: 1_700_000_000,
                trade_index: None,
            pending_hold_invoice: None,
            my_payout_invoice: None,
            needs_bond_invoice: false,
            needs_bond_payout: false,
            bond_payout_amount_sats: None,
            bond_payout_accepted: false,
            bond_payout_completed: false,
            terminal_at: None,
            counterparty_reputation: None,
            payer_declaration_hash: None,
            payer_declared_by_me: false,
            payer_history: None,
            cashu_escrow_locked: None,
            cashu_escrow_token: None,
            cashu_fee_token: None,
            note: None,
            min_fiat: None,
            max_fiat: None,
            dispute_id: None,
            payment_failed_attempts: None,
            payment_failed_retries_interval: None,
            payment_failed_reason: None,
            payout_proof: None,
            privacy_mode: false,
            rated: false,
            my_rating: None,
            fiat_was_sent: false,
            is_bond_invoice: None,
            bond_slashed_at: None,
            bond_payout_deadline: None,
            cancel_initiator: None,
            parent_order_id: None,
            child_order_id: None,
            next_trade_pubkey: None,
            next_trade_index: None,
            daemon_pubkey: String::new(),
            daemon_relays: Vec::new(),
                expires_at: None,
                pending_rotation_pubkey: None,
                pending_rotation_index: None,
                cashu_mint_url: None,
                cashu_pm_signatures: Vec::new(),
                scruple_receive_address: None,
                scruple_txid: None,
                fixed_price_sats: None,
                daemon_fee_rate: None,
                pending_payout_invoice: None,
                add_invoice_drift_warning: None,
            },
        ];
        let json = serde_json::to_string(&trades).unwrap();
        let parsed: Vec<Trade> = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.len(), 1);
    }

    #[test]
    fn test_trade_status_label_is_non_empty() {
        for s in [
            TradeStatus::Pending,
            TradeStatus::WaitingBuyerInvoice,
            TradeStatus::WaitingSellerToPay,
            TradeStatus::WaitingBond,
            TradeStatus::WaitingTakerBond,
            TradeStatus::WaitingMakerBond,
            TradeStatus::Active,
            TradeStatus::FiatSent,
            TradeStatus::Settled,
            TradeStatus::Success,
            TradeStatus::Canceled,
            TradeStatus::CancelPending,
            TradeStatus::CooperativelyCanceled,
            TradeStatus::CanceledByAdmin,
            TradeStatus::Expired,
            TradeStatus::Dispute,
            TradeStatus::PaymentFailed,
        ] {
            assert!(!s.label().is_empty());
        }
    }

    #[test]
    fn test_apply_status_updates_timestamp() {
        let trade = Trade::new_pending_at(
            1_700_000_000,
            "1".into(),
            "d".into(),
            "m".into(),
            TradeRole::Taker,
            "sell".into(),
            "100".into(),
            "EUR".into(),
            Some(1000),
            0.0,
            vec![],
            Some(0),
        );
        let updated = apply_status_at(&trade, TradeStatus::Active, 1_700_000_010);
        assert!(updated.updated_at >= trade.updated_at);
        assert_eq!(updated.status, TradeStatus::Active);
    }

    #[test]
    fn test_new_pending_at_smoke() {
        let trade = Trade::new_pending_at(
            1_700_000_000,
            "1".into(),
            "d".into(),
            "m".into(),
            TradeRole::Taker,
            "sell".into(),
            "100".into(),
            "EUR".into(),
            Some(1000),
            0.0,
            vec![],
            Some(0),
        );
        assert_eq!(trade.status, TradeStatus::Pending);
        assert_eq!(trade.created_at, 1_700_000_000);
        assert_eq!(trade.updated_at, 1_700_000_000);
    }

    #[test]
    fn test_upsert_in_vec_stage1_to_stage2_maker_no_duplicate() {
        let uuid = "11111111-1111-1111-1111-111111111111".to_string();
        let mut stage1 = Trade::new_pending_at(
            1_700_000_000,
            uuid.clone(),
            String::new(),
            String::new(),
            TradeRole::Taker, // Stage 1 defaults unknown role to Taker
            String::new(),
            String::new(),
            String::new(),
            None,
            0.0,
            vec![],
            Some(5),
        );
        stage1.my_trade_pubkey = Some("aa".repeat(32));

        let mut list = vec![stage1];

        let mut stage2 = list[0].clone();
        stage2.role = TradeRole::Maker; // Stage 2 discovers true role is Maker
        stage2.fiat_amount = "100".to_string();
        stage2.fiat_code = "USD".to_string();

        upsert_in_vec(&mut list, stage2);
        assert_eq!(list.len(), 1, "Stage 1 -> Stage 2 role upgrade must NOT duplicate the trade");
        assert_eq!(list[0].role, TradeRole::Maker);
        assert_eq!(list[0].fiat_amount, "100");
    }

    #[test]
    fn test_upsert_in_vec_privacy_mode_concurrent_same_role_coexist() {
        let shared_identity_pk = "bb".repeat(32);

        let mut t1 = Trade::new_pending_at(
            1_700_000_000,
            "22222222-2222-2222-2222-222222222222".to_string(),
            String::new(),
            String::new(),
            TradeRole::Taker,
            "sell".to_string(),
            "50".to_string(),
            "EUR".to_string(),
            None,
            0.0,
            vec!["SEPA".to_string()],
            None,
        );
        t1.privacy_mode = true;
        t1.my_trade_pubkey = Some(shared_identity_pk.clone());
        t1.last_request_id = Some(10);

        let mut t2 = t1.clone();
        t2.order_id = "33333333-3333-3333-3333-333333333333".to_string();
        t2.last_request_id = Some(20);

        let mut list = Vec::new();
        upsert_in_vec(&mut list, t1);
        upsert_in_vec(&mut list, t2);
        assert_eq!(
            list.len(),
            2,
            "two concurrent privacy-mode trades sharing identity pubkey must both survive"
        );
    }

    #[test]
    fn test_needs_monitoring_tracks_unclaimed_bonds_and_post_settlement_grace() {
        let now: i64 = 1_700_000_000;
        let mut trade = Trade::new_pending_at(
            now - 100,
            "44444444-4444-4444-4444-444444444444".to_string(),
            "daemon".to_string(),
            "maker".to_string(),
            TradeRole::Taker,
            "sell".to_string(),
            "50".to_string(),
            "USD".to_string(),
            Some(50_000),
            0.0,
            vec!["Strike".to_string()],
            Some(1),
        );
        // Non-terminal trade always needs monitoring.
        assert!(trade.needs_monitoring(now));

        // Terminal trade with unclaimed bond payout stays monitored even beyond 24h.
        trade.status = TradeStatus::CanceledByAdmin;
        trade.terminal_at = Some(now - 48 * 3600);
        trade.needs_bond_payout = true;
        trade.bond_payout_accepted = false;
        assert!(trade.needs_monitoring(now));

        // After bond invoice is accepted (in-flight payout), monitoring stays active
        // until BondPayoutCompleted so retry-exhaustion re-prompts are never missed.
        trade.bond_payout_accepted = true;
        assert!(trade.needs_monitoring(now));

        // Once bond payout completes (and past 24h grace), monitoring stops.
        trade.bond_payout_completed = true;
        trade.needs_bond_payout = false;
        assert!(!trade.needs_monitoring(now));

        // Completed trade stays monitored while unrated, and within 24h grace window when rated.
        trade.status = TradeStatus::Success;
        trade.rated = false;
        trade.terminal_at = Some(now - 48 * 3600);
        assert!(trade.needs_monitoring(now));

        trade.rated = true;
        trade.terminal_at = Some(now - 3600);
        assert!(trade.needs_monitoring(now));
        // Past 24h grace window once rated and without unclaimed bond, monitoring stops.
        trade.terminal_at = Some(now - 48 * 3600);
        assert!(!trade.needs_monitoring(now));
    }

    #[test]
    fn test_is_status_transition_allowed_for_role_permits_maker_book_republish() {
        // Maker can return to Pending from pre-Active states (e.g. taker timed out / bond paid).
        assert!(is_status_transition_allowed_for_role(
            TradeRole::Maker,
            &TradeStatus::WaitingMakerBond,
            &TradeStatus::Pending
        ));
        assert!(is_status_transition_allowed_for_role(
            TradeRole::Maker,
            &TradeStatus::WaitingBuyerInvoice,
            &TradeStatus::Pending
        ));
        // Taker MUST NOT regress to Pending.
        assert!(!is_status_transition_allowed_for_role(
            TradeRole::Taker,
            &TradeStatus::WaitingBuyerInvoice,
            &TradeStatus::Pending
        ));
        // Even Maker MUST NOT regress to Pending once Active.
        assert!(!is_status_transition_allowed_for_role(
            TradeRole::Maker,
            &TradeStatus::Active,
            &TradeStatus::Pending
        ));
    }

    #[test]
    fn test_kind_aware_progress_rank_and_post_retry_add_invoice_recovery() {
        // Sell order: WaitingBuyerInvoice (1) precedes WaitingSellerToPay (2).
        assert!(is_status_transition_allowed_for_trade_with_recovery(
            TradeRole::Taker,
            "sell",
            &TradeStatus::WaitingBuyerInvoice,
            &TradeStatus::WaitingSellerToPay,
            false,
        ));
        assert!(!is_status_transition_allowed_for_trade_with_recovery(
            TradeRole::Taker,
            "sell",
            &TradeStatus::WaitingSellerToPay,
            &TradeStatus::WaitingBuyerInvoice,
            false,
        ));

        // Buy order: WaitingSellerToPay (1) precedes WaitingBuyerInvoice (2).
        assert!(is_status_transition_allowed_for_trade_with_recovery(
            TradeRole::Maker,
            "buy",
            &TradeStatus::WaitingSellerToPay,
            &TradeStatus::WaitingBuyerInvoice,
            false,
        ));
        assert!(!is_status_transition_allowed_for_trade_with_recovery(
            TradeRole::Maker,
            "buy",
            &TradeStatus::WaitingBuyerInvoice,
            &TradeStatus::WaitingSellerToPay,
            false,
        ));

        // Post-retry DM Action::AddInvoice allows Settled | Success -> PaymentFailed
        // ONLY when `allow_payment_failed_recovery == true`.
        assert!(is_status_transition_allowed_for_trade_with_recovery(
            TradeRole::Taker,
            "sell",
            &TradeStatus::Success,
            &TradeStatus::PaymentFailed,
            true,
        ));
        assert!(!is_status_transition_allowed_for_trade_with_recovery(
            TradeRole::Taker,
            "sell",
            &TradeStatus::Success,
            &TradeStatus::PaymentFailed,
            false,
        ));
    }

    #[test]
    fn trades_cache_uses_stable_storage_keys_with_legacy_identity_fallback() {
        let vdom = dioxus::prelude::VirtualDom::new(|| dioxus::prelude::rsx! { div {} });
        let _rt_guard = dioxus::core::RuntimeGuard::new(vdom.runtime());
        let storage_keys = nostr::key::Keys::generate();
        let epoch1_identity = nostr::key::Keys::generate();
        let sample = vec![Trade::new_pending(
            "33333333-3333-3333-3333-333333333333".to_string(),
            "daemon".to_string(),
            "maker".to_string(),
            TradeRole::Maker,
            "sell".to_string(),
            "50".to_string(),
            "USD".to_string(),
            Some(50_000),
            0.0,
            vec!["SEPA".to_string()],
            Some(1),
        )];

        // Primary path: encrypt under stable storage_keys; decrypt succeeds even
        // when identity_keys differs (epoch >= 1).
        let ct = encrypt_trades_cache_with_keys(&sample, &storage_keys).expect("encrypt");
        assert!(ct.starts_with(TRADES_CIPHERTEXT_PREFIX));
        let decrypted =
            decrypt_trades_cache_with_keys(&ct, &storage_keys, Some(&epoch1_identity))
                .expect("decrypt with storage_keys");
        assert_eq!(decrypted, sample);
        // Must NOT be encrypted under epoch1_identity.
        assert!(decrypt_trades_cache_with_keys(&ct, &epoch1_identity, None).is_none());

        // Legacy fallback: a pre-fix cache encrypted under epoch1_identity still decrypts.
        let legacy_ct =
            encrypt_trades_cache_with_keys(&sample, &epoch1_identity).expect("legacy encrypt");
        let recovered =
            decrypt_trades_cache_with_keys(&legacy_ct, &storage_keys, Some(&epoch1_identity))
                .expect("legacy identity fallback");
        assert_eq!(recovered, sample);
    }

    #[test]
    fn test_cashu_track_bd_settled_to_dispute_allowed_only_for_cashu_escrow() {
        assert!(is_status_transition_allowed_for_trade_with_flags(
            TradeRole::Taker,
            "sell",
            &TradeStatus::Settled,
            &TradeStatus::Dispute,
            StatusTransitionOptions {
                allow_payment_failed_recovery: false,
                allow_invoice_updated_recovery: false,
                is_cashu_escrow: true,
            },
        ));
        assert!(!is_status_transition_allowed_for_trade_with_flags(
            TradeRole::Taker,
            "sell",
            &TradeStatus::Settled,
            &TradeStatus::Dispute,
            StatusTransitionOptions {
                allow_payment_failed_recovery: false,
                allow_invoice_updated_recovery: false,
                is_cashu_escrow: false,
            },
        ));

        let mut cashu_trade = default_test_trade(TradeStatus::Settled);
        cashu_trade.cashu_mint_url = Some("https://mint.example.com".to_string());
        let disputed_cashu = apply_status(&cashu_trade, TradeStatus::Dispute);
        assert_eq!(disputed_cashu.status, TradeStatus::Dispute);

        let ln_trade = default_test_trade(TradeStatus::Settled);
        let unchanged_ln = apply_status(&ln_trade, TradeStatus::Dispute);
        assert_eq!(unchanged_ln.status, TradeStatus::Settled);

        // CooperativelyCanceled is strictly terminal and MUST NOT transition to Dispute.
        assert!(!is_status_transition_allowed(
            &TradeStatus::CooperativelyCanceled,
            &TradeStatus::Dispute,
        ));
        let coop_canceled = default_test_trade(TradeStatus::CooperativelyCanceled);
        assert_eq!(
            apply_status(&coop_canceled, TradeStatus::Dispute).status,
            TradeStatus::CooperativelyCanceled
        );
    }
}
