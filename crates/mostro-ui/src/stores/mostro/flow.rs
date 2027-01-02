//! Mostro protocol flow message builders
//!
//! These functions construct the outbound `Message` values the client sends
//! to a Mostro daemon to progress through a trade's state machine. They do
//! NOT sign or publish — that is done by [`super::client::send_mostro_message`].
//!
//! Each builder applies the project's privacy-mode convention internally
//! (via [`maybe_trade_index_for_trade`]) so callers never accidentally leak the
//! monotonic trade counter when privacy mode is on.
//!
//! Reference: the daemon source at `/home/patrick/mostro/src/` and
//! `mostro-core 0.18.0`.

use mostro_core::prelude::*;
use std::str::FromStr;
use uuid::Uuid;

#[cfg(test)]
use super::keys::MostroKeys;

/// Trade index helper scoped to a specific trade's `privacy_mode` flag
/// (never the mutable global toggle).
///
/// In Full Privacy mode the client sends `trade_index: None` on the wire
/// (while still using a fresh per-trade keypair with `identity == sender`).
/// In Reputation mode it sends `Some(trade_index as i64)`.
pub fn maybe_trade_index_for_trade(trade_privacy_mode: bool, trade_index: u32) -> Option<i64> {
    if trade_privacy_mode {
        None
    } else {
        Some(trade_index as i64)
    }
}

/// Trade index helper reading `keys.privacy_mode` (kept for tests/legacy callers;
/// prefer [`maybe_trade_index_for_trade`] with the trade's own `privacy_mode`).
#[cfg(test)]
pub fn maybe_trade_index(keys: &MostroKeys, trade_index: u32) -> Option<i64> {
    maybe_trade_index_for_trade(keys.privacy_mode, trade_index)
}

/// Validate a BOLT11 invoice string or Lightning Address.
///
/// Accepts:
/// - `lnbc...` / `lntb...` / `lntbs...` / `lnbcrt...` BOLT11 invoice strings
///   matched against the configured daemon's Lightning network (default mainnet)
/// - `user@domain` Lightning Address patterns
///
/// Returns `Ok(())` if valid, `Err(reason)` otherwise.
#[cfg(test)]
pub fn validate_invoice(input: &str) -> std::result::Result<(), String> {
    validate_invoice_with_amount(input, None)
}

/// Expected net satoshis the buyer receives after half of Mostro's split fee.
pub fn expected_buyer_net_sats(book_sats: u64, fee_rate: Option<f64>) -> u64 {
    if book_sats == 0 {
        return 0;
    }
    let split_fee = fee_rate
        .filter(|r| *r > 0.0 && *r < 1.0)
        .map(|r| ((book_sats as f64) * r / 2.0).round() as u64)
        .unwrap_or(0);
    book_sats.saturating_sub(split_fee)
}

/// Validate that a buyer's fixed-amount invoice matches the expected payout
/// sats (`book_sats - split_fee` when the daemon charges a fee, or `book_sats`
/// when fee is zero), returning a descriptive error when the amount differs.
/// Zero-amount invoices are always allowed (`mostro/src/lightning/invoice.rs:194-197`).
pub fn validate_add_invoice_sats(
    invoice_sats: u64,
    book_sats: u64,
    fee_rate: Option<f64>,
) -> std::result::Result<(), String> {
    if invoice_sats == 0 || book_sats == 0 {
        return Ok(());
    }
    let expected_net = expected_buyer_net_sats(book_sats, fee_rate);
    let split_fee = book_sats.saturating_sub(expected_net);
    // Mostro's `validate_bolt11_invoice` requires `amount_sat == order.amount - order.fee`
    // (or `amount_sat == 0`). When a fee applies, gross `book_sats` is rejected by the
    // daemon, so only accept `expected_net` (±1 sat for floating-point rounding).
    let matches_expected = if split_fee > 0 {
        expected_net > 0 && invoice_sats.abs_diff(expected_net) <= 1
    } else {
        invoice_sats.abs_diff(book_sats) <= 1
    };
    if matches_expected {
        Ok(())
    } else if split_fee > 0 {
        Err(format!(
            "Invoice amount ({invoice_sats} sats) must equal net payout ({expected_net} sats after {split_fee} sats fee; gross order is {book_sats} sats) or be amountless"
        ))
    } else {
        Err(format!(
            "Invoice amount ({invoice_sats} sats) does not match expected ({book_sats} sats)"
        ))
    }
}

/// Default maximum `min_final_cltv_expiry_delta` enforced by Mostro daemons
/// (`mostro/src/lightning/invoice.rs:69`). Invoices exceeding this value trigger
/// an advisory warning in the UI.
pub const DEFAULT_MAX_FINAL_CLTV_EXPIRY_DELTA: u64 = 144;

fn allowed_bolt11_currencies(lnd_networks: &[String]) -> Vec<lightning_invoice::Currency> {
    if lnd_networks.is_empty() {
        return vec![lightning_invoice::Currency::Bitcoin];
    }
    let mut out = Vec::new();
    for net in lnd_networks {
        let mapped = match net.to_ascii_lowercase().as_str() {
            "mainnet" | "bitcoin" => Some(lightning_invoice::Currency::Bitcoin),
            "testnet" | "testnet3" | "testnet4" => Some(lightning_invoice::Currency::BitcoinTestnet),
            "signet" => Some(lightning_invoice::Currency::Signet),
            "regtest" => Some(lightning_invoice::Currency::Regtest),
            "simnet" => Some(lightning_invoice::Currency::Simnet),
            _ => None,
        };
        if let Some(c) = mapped
            && !out.contains(&c)
        {
            out.push(c);
        }
    }
    if out.is_empty() {
        out.push(lightning_invoice::Currency::Bitcoin);
    }
    out
}

/// Return an advisory warning string when a BOLT-11 payout invoice specifies a
/// `min_final_cltv_expiry_delta` exceeding Mostro's default limit (`144` blocks).
pub fn bolt11_cltv_expiry_warning(input: &str) -> Option<String> {
    let normalized = normalize_payment_request(input);
    let lower = normalized.to_ascii_lowercase();
    if !(lower.starts_with("lnbc") || lower.starts_with("lntb") || lower.starts_with("lnsb")) {
        return None;
    }
    let inv = lightning_invoice::Bolt11Invoice::from_str(&normalized).ok()?;
    let cltv = inv.min_final_cltv_expiry_delta();
    if cltv > DEFAULT_MAX_FINAL_CLTV_EXPIRY_DELTA {
        Some(format!(
            "Invoice min_final_cltv_expiry_delta ({cltv} blocks) exceeds Mostro's default cap ({DEFAULT_MAX_FINAL_CLTV_EXPIRY_DELTA} blocks) and may be rejected by the daemon."
        ))
    } else {
        None
    }
}

/// Validate a fixed-amount buyer invoice against an authoritative net satoshi
/// payout amount already quoted by the daemon (`Action::AddInvoice` /
/// `HoldInvoicePaymentAccepted`), where `mostro/src/lightning/invoice.rs:195`
/// requires exact equality (`amount_sat == expected_net` or `amount_sat == 0`).
pub fn validate_add_invoice_exact_net_sats(
    invoice_sats: u64,
    expected_net_sats: u64,
) -> std::result::Result<(), String> {
    if invoice_sats == 0 || expected_net_sats == 0 {
        return Ok(());
    }
    if invoice_sats == expected_net_sats {
        Ok(())
    } else {
        Err(format!(
            "Invoice amount ({invoice_sats} sats) must equal the daemon's exact net payout ({expected_net_sats} sats) or be amountless"
        ))
    }
}

/// Validate a BOLT-11 invoice, Lightning Address (`user@domain`), or Bech32
/// LNURL (`lnurl1...`) against an authoritative net satoshi payout already
/// quoted by the daemon (no second fee subtraction, exact sat match).
pub fn validate_invoice_for_node_exact_net(
    input: &str,
    expected_net_sats: Option<u64>,
    lnd_networks: &[String],
    invoice_expiration_window: Option<u64>,
    min_order_amount: Option<u64>,
    now_secs: u64,
) -> std::result::Result<(), String> {
    validate_invoice_for_node_inner(
        input,
        expected_net_sats,
        None,
        true,
        lnd_networks,
        invoice_expiration_window,
        min_order_amount,
        now_secs,
    )
}

/// Validate a BOLT-11 invoice, Lightning Address (`user@domain`), or Bech32
/// LNURL (`lnurl1...`) against all daemon constraints:
/// - expiry >= `now_secs + invoice_expiration_window`
/// - network in `lnd_networks` (`mainnet`, `testnet`, `signet`, `regtest`)
/// - minimum payment amount (`min_order_amount`)
/// - expected payout amount match (net derived from gross `expected_sats` and `fee_rate`, ±1 sat)
pub fn validate_invoice_for_node_full(
    input: &str,
    expected_sats: Option<u64>,
    fee_rate: Option<f64>,
    lnd_networks: &[String],
    invoice_expiration_window: Option<u64>,
    min_order_amount: Option<u64>,
    now_secs: u64,
) -> std::result::Result<(), String> {
    validate_invoice_for_node_inner(
        input,
        expected_sats,
        fee_rate,
        false,
        lnd_networks,
        invoice_expiration_window,
        min_order_amount,
        now_secs,
    )
}

/// Normalize a user-entered Lightning payment request (BOLT-11, LNURL, or
/// Lightning Address) before validation and wire transmission: trims outer
/// whitespace and strips any case-insensitive `lightning:` URI scheme prefix
/// (which `mostrod`'s `Bolt11Invoice::from_str` / `LightningAddress::from_str`
/// rejects with `CantDo(InvalidInvoice)`).
pub fn normalize_payment_request(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed
        .get(..10)
        .is_some_and(|p| p.eq_ignore_ascii_case("lightning:"))
    {
        trimmed[10..]
            .trim()
            .trim_start_matches("//")
            .trim()
            .to_string()
    } else {
        trimmed.to_string()
    }
}

#[allow(clippy::too_many_arguments)]
fn validate_invoice_for_node_inner(
    input: &str,
    expected_sats: Option<u64>,
    fee_rate: Option<f64>,
    exact_net: bool,
    lnd_networks: &[String],
    invoice_expiration_window: Option<u64>,
    min_order_amount: Option<u64>,
    now_secs: u64,
) -> std::result::Result<(), String> {
    let normalized = normalize_payment_request(input);
    if normalized.is_empty() {
        return Err("Invoice is empty".to_string());
    }
    let stripped = normalized.as_str();
    let lower = stripped.to_ascii_lowercase();
    if lower.starts_with("lnbc") || lower.starts_with("lntb") || lower.starts_with("lnsb") {
        match lightning_invoice::Bolt11Invoice::from_str(stripped) {
            Ok(inv) => {
                if let Some(expiry) = inv.expires_at() {
                    let exp_secs = expiry.as_secs();
                    if exp_secs <= now_secs {
                        return Err("Invoice has expired".to_string());
                    }
                    if let Some(min_window) = invoice_expiration_window
                        && min_window > 0
                        && exp_secs < now_secs.saturating_add(min_window)
                    {
                        let remaining = exp_secs.saturating_sub(now_secs);
                        return Err(format!(
                            "Invoice expires too soon ({remaining}s remaining); this daemon requires at least {min_window}s before expiry."
                        ));
                    }
                }
                let allowed = allowed_bolt11_currencies(lnd_networks);
                if !allowed.contains(&inv.currency()) {
                    return Err(format!(
                        "Invoice is for {:?}, expected {:?}",
                        inv.currency(),
                        allowed
                    ));
                }
                let cltv = inv.min_final_cltv_expiry_delta();
                if cltv > DEFAULT_MAX_FINAL_CLTV_EXPIRY_DELTA {
                    log::warn!(
                        "mostro: BOLT-11 payout invoice min_final_cltv_expiry_delta ({cltv}) exceeds default cap ({DEFAULT_MAX_FINAL_CLTV_EXPIRY_DELTA})"
                    );
                }
                if let Some(msats) = inv.amount_milli_satoshis() {
                    if msats % 1000 != 0 {
                        return Err(
                            "Invoice must specify whole satoshis (sub-satoshi millisatoshis are rejected by Mostro)"
                                .to_string(),
                        );
                    }
                    let invoice_sats = msats / 1000;
                    if let Some(min_sats) = min_order_amount
                        && invoice_sats > 0
                        && invoice_sats < min_sats
                    {
                        return Err(format!(
                            "Invoice amount ({invoice_sats} sats) is below this daemon's minimum payment ({min_sats} sats)"
                        ));
                    }
                    if let Some(expected) = expected_sats {
                        if exact_net {
                            validate_add_invoice_exact_net_sats(invoice_sats, expected)?;
                        } else {
                            validate_add_invoice_sats(invoice_sats, expected, fee_rate)?;
                        }
                    }
                }
                Ok(())
            }
            Err(e) => Err(format!("Invalid BOLT11 invoice: {e}")),
        }
    } else if lower.starts_with("lnurl1") {
        if !stripped.contains('%')
            && matches!(
                nostrblue_protocol::zap_splits::LightningSplitTarget::parse(stripped),
                Some(nostrblue_protocol::zap_splits::LightningSplitTarget::Lud06(_))
            )
        {
            Ok(())
        } else {
            Err("Invalid LNURL string (must be valid Bech32 lnurl1... encoding a public HTTPS endpoint)".to_string())
        }
    } else if stripped.contains('@') {
        if !stripped.contains('%')
            && matches!(
                nostrblue_protocol::zap_splits::LightningSplitTarget::parse(stripped),
                Some(nostrblue_protocol::zap_splits::LightningSplitTarget::Lud16(_))
            )
        {
            Ok(())
        } else {
            Err("Invalid Lightning Address format or non-public host".to_string())
        }
    } else {
        Err(
            "Expected a BOLT11 invoice (lnbc...), Lightning Address (user@domain), or LNURL (lnurl1...)"
                .to_string(),
        )
    }
}

#[cfg(test)]
pub fn validate_invoice_with_amount(
    input: &str,
    expected_sats: Option<u64>,
) -> std::result::Result<(), String> {
    let (networks, fee, exp_window, min_sats) = dioxus::core::Runtime::try_current()
        .and_then(|_| super::node_config::try_get())
        .map(|n| {
            (
                n.lnd_networks,
                n.fee,
                n.invoice_expiration_window,
                n.min_order_amount,
            )
        })
        .unwrap_or_default();
    validate_invoice_for_node_full(
        input,
        expected_sats,
        fee,
        &networks,
        exp_window,
        min_sats,
        crate::platform::timestamp::now_secs(),
    )
}

/// Build a request id counter (monotonic per session, just a u64).
pub fn next_request_id() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    COUNTER.fetch_add(1, Ordering::Relaxed)
}

/// Take an existing `sell` order.
///
/// Per the daemon (`take_sell.rs`):
/// - No payload: pure "I'll take whatever amount" — daemon will reply
///   with `AddInvoice(SmallOrder)` (no-bond) or `PayBondInvoice` first
///   (bond case).
/// - `PaymentRequest(None, bolt11, Some(fiat_amt))`: "I'll take this much
///   fiat and here's my payout invoice" — the third field is the **fiat
///   amount** for range-order partial takes (NOT sats). Daemon will reply
///   with `WaitingSellerToPay` (or `PayBondInvoice` first).
/// - `PaymentRequest(None, bolt11, None)`: buyer provides a payout
///   invoice and lets the daemon compute sats from the order's market
///   quote (the default for non-range orders).
///
/// See `mostro-cli/src/cli/take_order.rs:22-43` for the reference
/// implementation: amount is `None` unless `-a <fiat>` was passed for a
/// range-order partial take.
pub fn take_sell(
    privacy_mode: bool,
    order_id: Uuid,
    trade_index: u32,
    buyer_invoice: Option<String>,
    range_fiat_amount: Option<i64>,
) -> Message {
    let payload = match (buyer_invoice, range_fiat_amount) {
        (Some(bolt11), amt) => Some(Payload::PaymentRequest(None, bolt11, amt)),
        (None, Some(amt)) => Some(Payload::Amount(amt)),
        (None, None) => None,
    };
    Message::new_order(
        Some(order_id),
        Some(next_request_id()),
        maybe_trade_index_for_trade(privacy_mode, trade_index),
        Action::TakeSell,
        payload,
    )
}

/// Take an existing `buy` order.
///
/// Per the daemon (`take_buy.rs`): payload is usually `None` (we want
/// the full amount). The daemon replies with `PayInvoice(SmallOrder, bolt11)`
/// to the taker (we are now the seller).
pub fn take_buy(
    privacy_mode: bool,
    order_id: Uuid,
    trade_index: u32,
    amount_override: Option<i64>,
) -> Message {
    let payload = amount_override.map(Payload::Amount);
    Message::new_order(
        Some(order_id),
        Some(next_request_id()),
        maybe_trade_index_for_trade(privacy_mode, trade_index),
        Action::TakeBuy,
        payload,
    )
}

/// Buyer sends their payout invoice.
///
/// Sent in response to `AddInvoice(SmallOrder)` from the daemon.
/// Per `add_invoice.rs` the payload is `PaymentRequest(None, bolt11, None)`.
pub fn add_invoice(
    privacy_mode: bool,
    order_id: Uuid,
    trade_index: u32,
    bolt11: String,
) -> Message {
    Message::new_order(
        Some(order_id),
        Some(next_request_id()),
        maybe_trade_index_for_trade(privacy_mode, trade_index),
        Action::AddInvoice,
        Some(Payload::PaymentRequest(None, bolt11, None)),
    )
}

/// User provides a bond invoice in response to `Action::AddBondInvoice` from
/// the daemon. Payload is `PaymentRequest(None, bolt11, None)`.
pub fn add_bond_invoice(
    privacy_mode: bool,
    order_id: Uuid,
    trade_index: u32,
    bolt11: String,
) -> Message {
    Message::new_order(
        Some(order_id),
        Some(next_request_id()),
        maybe_trade_index_for_trade(privacy_mode, trade_index),
        Action::AddBondInvoice,
        Some(Payload::PaymentRequest(None, bolt11, None)),
    )
}

/// Buyer notifies the daemon that fiat has been sent off-chain.
///
/// Per the daemon this is `Action::FiatSent` with no payload. After this,
/// the daemon sends `FiatSentOk(Peer)` to the seller, disclosing the
/// counterparty's trade pubkey — which is what unlocks chat.
///
/// E1: passing `next_trade = Some(...)` while `privacy_mode` is true
/// is dropped to preserve privacy semantics.
pub fn fiat_sent(
    privacy_mode: bool,
    order_id: Uuid,
    trade_index: u32,
    next_trade: Option<(String, u32)>,
) -> Message {
    let next_trade = sanitize_next_trade(privacy_mode, next_trade);
    let payload = next_trade.map(|(pk, idx)| Payload::NextTrade(pk, idx));
    Message::new_order(
        Some(order_id),
        Some(next_request_id()),
        maybe_trade_index_for_trade(privacy_mode, trade_index),
        Action::FiatSent,
        payload,
    )
}

/// Seller releases the hold invoice funds.
///
/// Per the daemon: no payload. After this, the daemon settles the hold
/// invoice and pays the buyer's invoice. Both sides receive `Rate` next.
///
/// E1: same privacy-mode guard as `fiat_sent` — see that function's docs.
pub fn release(
    privacy_mode: bool,
    order_id: Uuid,
    trade_index: u32,
    next_trade: Option<(String, u32)>,
) -> Message {
    let next_trade = sanitize_next_trade(privacy_mode, next_trade);
    let payload = next_trade.map(|(pk, idx)| Payload::NextTrade(pk, idx));
    Message::new_order(
        Some(order_id),
        Some(next_request_id()),
        maybe_trade_index_for_trade(privacy_mode, trade_index),
        Action::Release,
        payload,
    )
}

/// E1: privacy-mode guard for `Payload::NextTrade`. Range-order continuation
/// binds the child slice to a maker-supplied `next_trade_pubkey`
/// (`mostro/src/app/release.rs`), which would correlate child slices across
/// trades if emitted in privacy mode; drop it in privacy mode to preserve
/// unlinkability.
fn sanitize_next_trade(
    privacy_mode: bool,
    next_trade: Option<(String, u32)>,
) -> Option<(String, u32)> {
    if privacy_mode && next_trade.is_some() {
        // Log a warning instead of debug_assert — the production behavior
        // is to silently drop the payload (so a stale caller doesn't crash
        // the app), and tests need to verify that runtime behavior.
        log::warn!(
            "Dropping NextTrade payload in privacy mode (range order continuation is \
             incompatible with privacy mode — would correlate child slices across trades)."
        );
        return None;
    }
    next_trade
}

/// Cancel a trade. Works at most pre-settlement states, with daemon behavior:
///
/// - For `Pending` / `WaitingPayment` / `WaitingBuyerInvoice` /
///   `WaitingTakerBond` / `WaitingMakerBond`: unilateral cancel is accepted.
///   Daemon sends `Canceled` to the user.
/// - For `Active` / `FiatSent` / `Dispute`: cooperative cancel. Daemon sends
///   `CooperativeCancelInitiatedByYou` to the user, and waits for the
///   counterparty's `Action::Cancel`. When both sides have agreed, both
///   receive `Action::Canceled`. (`SettledHoldInvoice` is NOT cooperatively
///   cancelable on `mostrod v0.20.5`.)
pub fn cancel(privacy_mode: bool, order_id: Uuid, trade_index: u32) -> Message {
    Message::new_order(
        Some(order_id),
        Some(next_request_id()),
        maybe_trade_index_for_trade(privacy_mode, trade_index),
        Action::Cancel,
        None,
    )
}

/// Accept a counterparty's cooperative cancel request.
///
/// Sent in response to `CooperativeCancelInitiatedByPeer`. The daemon's
/// `cancel_active_order` (`mostro/src/app/cancel.rs:573-621`) routes both
/// the initiator's and the confirmer's `Action::Cancel` through the same
/// entry point and distinguishes them via `order.cancel_initiator_pubkey`:
/// the first `Cancel` records the initiator (step 1), the second `Cancel`
/// from the counterparty completes the cooperative cancel (step 2) and
/// prompts the daemon to emit `Action::CooperativeCancelAccepted` to both
/// parties.
///
/// Note: `Action::CooperativeCancelAccepted` is a server-push action only.
/// Sending it from the client silently does nothing (the daemon's router
/// falls through to the `_ => Ok(())` catch-all at `app.rs:258-261`).
pub fn accept_cancel(privacy_mode: bool, order_id: Uuid, trade_index: u32) -> Message {
    Message::new_order(
        Some(order_id),
        Some(next_request_id()),
        maybe_trade_index_for_trade(privacy_mode, trade_index),
        Action::Cancel,
        None,
    )
}

/// Open a dispute on an active trade.
///
/// Per the daemon (`dispute.rs`): preconditions are status `Active` or
/// `FiatSent`, and the sender must be either the buyer or seller on the
/// order. The daemon replies with `DisputeInitiatedByYou` to the sender
/// and `DisputeInitiatedByPeer` to the counterparty, each with
/// `Payload::Dispute(dispute_id, None)`.
pub fn dispute(privacy_mode: bool, order_id: Uuid, trade_index: u32) -> Message {
    Message::new_order(
        Some(order_id),
        Some(next_request_id()),
        maybe_trade_index_for_trade(privacy_mode, trade_index),
        Action::Dispute,
        None,
    )
}

/// Submit a rating for a completed trade (1..=5).
pub fn rate_user(
    privacy_mode: bool,
    order_id: Uuid,
    trade_index: u32,
    rating: u8,
) -> Result<Message, String> {
    if !(1..=5).contains(&rating) {
        return Err(format!("rating {rating} out of range (1..=5)"));
    }
    Ok(Message::new_order(
        Some(order_id),
        Some(next_request_id()),
        maybe_trade_index_for_trade(privacy_mode, trade_index),
        Action::RateUser,
        Some(Payload::RatingUser(rating)),
    ))
}

/// Maker publishes a new order.
///
/// Per the daemon (`new_order.rs`): payload is `Order(SmallOrder)`. The
/// daemon assigns the final order id and acknowledges with `NewOrder`
/// (with the same payload, but the order now has its canonical id). On
/// a taker, the maker receives `BuyerTookOrder(SmallOrder)`.
pub fn new_order(
    privacy_mode: bool,
    order: SmallOrder,
    trade_index: u32,
) -> Message {
    Message::new_order(
        order.id,
        Some(next_request_id()),
        maybe_trade_index_for_trade(privacy_mode, trade_index),
        Action::NewOrder,
        Some(Payload::Order(order)),
    )
}

/// Ask the daemon to restore the user's session state.
///
/// Per the daemon (`restore_session.rs` & `app.rs::manage_errors`): payload is
/// `None`. Setting a monotonic `request_id` lets `restore.rs` fast-fail on
/// correlated `CantDo` refusals (which echo `request_id`), while successful
/// `RestoreSession` replies still match with `request_id: None`.
pub fn restore_session() -> Message {
    Message::Restore(MessageKind::new(
        None,
        Some(next_request_id()),
        None,
        Action::RestoreSession,
        None,
    ))
}

/// Ask the daemon for the last trade index it has seen for this user.
///
/// Built inline because `Message::new_last_trade_index` does not exist
/// in `mostro-core 0.11.5`. The daemon ignores the payload and replies
/// with `Message::Restore(MessageKind { action: LastTradeIndex, .. })`.
pub fn last_trade_index() -> Message {
    Message::Restore(MessageKind::new(
        None,
        Some(next_request_id()),
        None,
        Action::LastTradeIndex,
        None,
    ))
}

/// Ask Mostro for this identity's own reputation (`Action::UserInfo`).
pub fn user_info() -> Message {
    Message::Restore(MessageKind::new(
        None,
        Some(next_request_id()),
        None,
        Action::UserInfo,
        None,
    ))
}

/// Admin/solver read-only query for an order's ground-truth state (`Action::AdminOrderInfo`).
pub fn admin_order_info(order_id: Uuid) -> Message {
    Message::new_order(
        Some(order_id),
        Some(next_request_id()),
        None,
        Action::AdminOrderInfo,
        None,
    )
}

/// Request full `SmallOrder` details for a list of order IDs.
///
/// The daemon replies with `Action::Orders(Payload::Orders(Vec<SmallOrder>))`
/// where each `SmallOrder` includes `buyer_trade_pubkey` and
/// `seller_trade_pubkey` for role derivation during restore Stage 2.
pub fn request_orders(order_ids: Vec<Uuid>) -> Message {
    Message::new_order(
        None,
        Some(next_request_id()),
        None,
        Action::Orders,
        Some(Payload::Ids(order_ids)),
    )
}

/// Buyer declares a hash-only commitment to the fiat account they will pay from
/// (`mostro` v0.20.5 anti-triangulation).
pub fn declare_payer(
    privacy_mode: bool,
    order_id: Uuid,
    trade_index: u32,
    payment_hash: String,
) -> Result<Message, String> {
    if !mostro_core::payer::is_valid_payment_hash(&payment_hash) {
        return Err("Invalid payment hash (must be 64 lowercase hex characters)".to_string());
    }
    Ok(Message::new_order(
        Some(order_id),
        Some(next_request_id()),
        maybe_trade_index_for_trade(privacy_mode, trade_index),
        Action::DeclarePayer,
        Some(Payload::PayerDeclaration(
            mostro_core::payer::PayerDeclaration::new(payment_hash),
        )),
    ))
}

/// Seller manually queries aggregate payer history (`Action::PaymentHistory`, `payload: None`).
/// Retained for protocol completeness; `mostro` v0.20.5 pushes `PaymentHistory` automatically
/// and does not currently route inbound queries.
#[allow(dead_code)]
pub fn query_payment_history(
    privacy_mode: bool,
    order_id: Uuid,
    trade_index: u32,
) -> Message {
    Message::new_order(
        Some(order_id),
        Some(next_request_id()),
        maybe_trade_index_for_trade(privacy_mode, trade_index),
        Action::PaymentHistory,
        None,
    )
}

/// Request a signed kind-38388 portable reputation attestation from the active
/// daemon for `destination_hex` (with optional `ReputationRebind` event JSON).
/// Uses `Message::Order` so `mostro/src/app.rs:564` replies with `CantDo` on error
/// instead of silently dropping errors (as `Message::Restore` does).
pub fn export_reputation(destination_hex: String, rebind_json: Option<String>) -> Message {
    Message::new_order(
        None,
        Some(next_request_id()),
        None,
        Action::ExportReputation,
        Some(Payload::ReputationExportRequest(
            mostro_core::message::ReputationExportRequest {
                destination: destination_hex,
                rebind: rebind_json,
            },
        )),
    )
}

/// Import a verified kind-38388 portable reputation attestation JSON on the
/// active daemon. Uses `Message::Order` so `CantDo` refusals are delivered back.
pub fn import_reputation(attestation_json: String) -> Message {
    Message::new_order(
        None,
        Some(next_request_id()),
        None,
        Action::ImportReputation,
        Some(Payload::ReputationAttestation(attestation_json)),
    )
}

/// Rotate the maker's pre-trade pubkey on a `Pending` / `WaitingTakerBond`
/// order (`mostro/src/app/trade_pubkey.rs`). Must be wrapped with the NEW
/// `trade_keys` and the maker's master `identity_keys`.
pub fn rotate_trade_pubkey(order_id: Uuid) -> Message {
    Message::new_order(
        Some(order_id),
        Some(next_request_id()),
        None,
        Action::TradePubkey,
        None,
    )
}

/// Submit a 2-of-3 Cashu escrow lock proof for an order (`Action::AddCashuEscrow`).
/// Per `mostro/src/app/add_cashu_escrow.rs`, payload MUST be `Payload::CashuLockProof`.
pub fn add_cashu_escrow(
    privacy_mode: bool,
    order_id: Uuid,
    trade_index: u32,
    lock_proof: CashuLockProof,
) -> Message {
    Message::new_order(
        Some(order_id),
        Some(next_request_id()),
        maybe_trade_index_for_trade(privacy_mode, trade_index),
        Action::AddCashuEscrow,
        Some(Payload::CashuLockProof(lock_proof)),
    )
}

/// Send a free-form text chat message to the counterparty.
///
/// Per `send_dm.rs`: action is `SendDm`, payload is `TextMessage(body)`.
/// The wrapping itself uses [`crate::stores::mostro::chat::encode_chat_event`]
/// (kind-14 K_conv/K_sign envelope), not the protocol `wrap_message`. The
/// caller must construct the `SharedKey` via
/// [`SharedKey::derive`](mostro_core::prelude::SharedKey::derive) and
/// pass the `trade_keys` used to derive it.
#[cfg(test)]
pub fn send_dm(body: String) -> Message {
    Message::new_dm(
        None,
        Some(next_request_id()),
        Action::SendDm,
        Some(Payload::TextMessage(body)),
    )
}

/// Permission level for a dispute solver.
///
/// C3: permission level for a dispute solver. Mirrors the daemon's
/// `npub`/`:read`/`:read-write`/`:write` suffix matrix
/// (see `mostro/src/app/admin_add_solver.rs:12-44` and
/// `docs/SOLVER_PERMISSION_LEVELS.md`).
///
/// - `ReadOnly` → `npub:read` (category 1)
/// - `ReadWrite` → bare `npub` (category 2, the daemon's default)
#[allow(clippy::enum_variant_names)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SolverPermission {
    ReadOnly,
    ReadWrite,
}

/// Build an `AdminAddSolver` message to register a new dispute solver.
///
/// Per the daemon's `admin_add_solver.rs:12-44`, the payload is a
/// `TextMessage` whose content is either a bare npub (defaults to
/// read-write) or `"npub:read"` for read-only. The `dispute_id` is a
/// throwaway UUID (there is no real dispute context for this action).
pub fn admin_add_solver(solver_npub: String, permission: SolverPermission) -> Message {
    let text = match permission {
        SolverPermission::ReadWrite => solver_npub,
        SolverPermission::ReadOnly => format!("{solver_npub}:read"),
    };
    Message::new_dispute(
        Some(uuid::Uuid::new_v4()),
        Some(next_request_id()),
        None,
        Action::AdminAddSolver,
        Some(Payload::TextMessage(text)),
    )
}

/// Build an `AdminTakeDispute` message to claim a dispute for resolution.
///
/// Sent by a solver/admin to the daemon; the daemon responds with
/// `AdminTookDispute` carrying the `SolverDisputeInfo` (buyer/seller pubkeys).
/// `dispute_id` is the UUID assigned by the daemon when the dispute was opened.
#[cfg(test)]
pub fn admin_take_dispute(dispute_id: Uuid) -> Message {
    Message::new_dispute(
        Some(dispute_id),
        None,
        None,
        Action::AdminTakeDispute,
        None,
    )
}

/// Build an `AdminSettle` message for `order_id`, optionally directing a bond slash.
///
/// Per `mostro/src/app/admin_settle.rs:49`, `get_order(&msg, pool)` looks up the
/// order by `order_id` (NOT `dispute_id`).
#[cfg(test)]
pub fn admin_settle(order_id: Uuid, slash: BondSlash) -> Message {
    Message::new_dispute(
        Some(order_id),
        None,
        None,
        Action::AdminSettle,
        bond_resolution_payload(slash),
    )
}

/// Build an `AdminCancel` message for `order_id`, optionally directing a bond slash.
/// Per `mostro/src/app/admin_cancel.rs:70`, `get_order(&msg, pool)` looks up the
/// order by `order_id` (NOT `dispute_id`).
#[cfg(test)]
pub fn admin_cancel(order_id: Uuid, slash: BondSlash) -> Message {
    Message::new_dispute(
        Some(order_id),
        None,
        None,
        Action::AdminCancel,
        bond_resolution_payload(slash),
    )
}

/// Which side(s) of a dispute get their anti-abuse bond slashed by an
/// admin settle/cancel decision. Matches the daemon's `BondResolution`
/// `{ slash_seller, slash_buyer }` semantics.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BondSlash {
    /// Release both bonds (neither side slashed). `payload: null`.
    None,
    /// Forfeit the seller's bond.
    Seller,
    /// Forfeit the buyer's bond.
    Buyer,
    /// Forfeit both bonds.
    Both,
}

/// Build the `BondResolution` payload for an admin settle/cancel, or `None`
/// for release-by-default. A slash against a side with no active bond is
/// rejected by the daemon with `CantDo(InvalidPayload)`.
#[cfg(test)]
fn bond_resolution_payload(slash: BondSlash) -> Option<Payload> {
    match slash {
        BondSlash::None => None,
        BondSlash::Seller => Some(Payload::BondResolution(BondResolution {
            slash_seller: true,
            slash_buyer: false,
        })),
        BondSlash::Buyer => Some(Payload::BondResolution(BondResolution {
            slash_seller: false,
            slash_buyer: true,
        })),
        BondSlash::Both => Some(Payload::BondResolution(BondResolution {
            slash_seller: true,
            slash_buyer: true,
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostrblue_protocol::wallet_keys;

    fn test_keys() -> MostroKeys {
        let words = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let id = wallet_keys::derive_nostr_hd_key(words, None, 38383, 0, 0).unwrap();
        let trade_branch = wallet_keys::NostrHdBranchKey::from_mnemonic(words, None, 38383, 0).unwrap();
        MostroKeys {
            mnemonic: crate::utils::zeroize_string::ZeroizeString(words.to_string()),
            trade_index: 0,
            identity_keys: id.clone(),
            storage_keys: id,
            identity_epoch: 0,
            identity_epoch_seq: 0,
            owner_pubkey_hex: None,
            privacy_mode: false,
            trade_branch,
        }
    }

    #[test]
    fn test_maybe_trade_index_normal_mode() {
        let k = test_keys();
        assert_eq!(maybe_trade_index(&k, 5), Some(5));
    }

    #[test]
    fn test_maybe_trade_index_privacy_mode_strips_value() {
        let mut k = test_keys();
        k.privacy_mode = true;
        assert_eq!(maybe_trade_index(&k, 5), None);
    }

    #[test]
    fn test_take_sell_no_payload() {
        let oid = Uuid::new_v4();
        let m = take_sell(false, oid, 0, None, None);
        match m {
            Message::Order(kind) => {
                assert_eq!(kind.action, Action::TakeSell);
                assert!(kind.payload.is_none());
                assert_eq!(kind.id, Some(oid));
                assert_eq!(kind.trade_index, Some(0));
            }
            _ => panic!("expected Order variant"),
        }
    }

    #[test]
    fn test_take_sell_with_buyer_invoice() {
        let oid = Uuid::new_v4();
        let m = take_sell(false, oid, 1, Some("lnbc...".to_string()), None);
        let kind = m.get_inner_message_kind();
        assert_eq!(kind.action, Action::TakeSell);
        match kind.payload.as_ref().unwrap() {
            Payload::PaymentRequest(_, bolt11, amt) => {
                assert_eq!(bolt11, "lnbc...");
                // Amount field defaults to None for non-range orders so the
                // daemon computes sats from the market quote.
                assert_eq!(*amt, None);
            }
            _ => panic!("expected PaymentRequest"),
        }
    }

    #[test]
    fn test_take_sell_with_range_fiat_amount() {
        let oid = Uuid::new_v4();
        // Range-order partial take: third field is the fiat amount.
        let m = take_sell(
            false,
            oid,
            1,
            Some("lnbc...".to_string()),
            Some(250),
        );
        let kind = m.get_inner_message_kind();
        match kind.payload.as_ref().unwrap() {
            Payload::PaymentRequest(_, bolt11, amt) => {
                assert_eq!(bolt11, "lnbc...");
                assert_eq!(*amt, Some(250));
            }
            _ => panic!("expected PaymentRequest"),
        }
    }

    #[test]
    fn test_take_sell_privacy_mode_hides_index() {
        let m = take_sell(true, Uuid::new_v4(), 7, None, None);
        let kind = m.get_inner_message_kind();
        assert!(kind.trade_index.is_none());
    }

    #[test]
    fn test_take_buy_default_no_payload() {
        let m = take_buy(false, Uuid::new_v4(), 0, None);
        let kind = m.get_inner_message_kind();
        assert_eq!(kind.action, Action::TakeBuy);
        assert!(kind.payload.is_none());
    }

    #[test]
    fn test_add_invoice_carries_bolt11() {
        let m = add_invoice(false, Uuid::new_v4(), 0, "lnbc100...".to_string());
        let kind = m.get_inner_message_kind();
        assert_eq!(kind.action, Action::AddInvoice);
        match kind.payload.as_ref().unwrap() {
            Payload::PaymentRequest(_, b, a) => {
                assert_eq!(b, "lnbc100...");
                assert!(a.is_none());
            }
            _ => panic!("expected PaymentRequest"),
        }
    }

    #[test]
    fn test_add_bond_invoice_carries_bolt11() {
        let m = add_bond_invoice(false, Uuid::new_v4(), 0, "lnbc50...".to_string());
        let kind = m.get_inner_message_kind();
        assert_eq!(kind.action, Action::AddBondInvoice);
        match kind.payload.as_ref().unwrap() {
            Payload::PaymentRequest(_, b, a) => {
                assert_eq!(b, "lnbc50...");
                assert!(a.is_none());
            }
            _ => panic!("expected PaymentRequest"),
        }
    }

    #[test]
    fn test_fiat_sent_no_payload() {
        let m = fiat_sent(false, Uuid::new_v4(), 0, None);
        let kind = m.get_inner_message_kind();
        assert_eq!(kind.action, Action::FiatSent);
        assert!(kind.payload.is_none());
    }

    #[test]
    fn test_release_no_payload() {
        let m = release(false, Uuid::new_v4(), 0, None);
        let kind = m.get_inner_message_kind();
        assert_eq!(kind.action, Action::Release);
        assert!(kind.payload.is_none());
    }

    #[test]
    fn test_release_with_next_trade() {
        let next_pk = "02abcdef".to_string();
        let m = release(false, Uuid::new_v4(), 0, Some((next_pk.clone(), 5)));
        let kind = m.get_inner_message_kind();
        assert_eq!(kind.action, Action::Release);
        match kind.payload.as_ref().unwrap() {
            Payload::NextTrade(pk, idx) => {
                assert_eq!(pk, &next_pk);
                assert_eq!(*idx, 5);
            }
            _ => panic!("expected NextTrade"),
        }
    }

    /// E1: range-order continuation (`Payload::NextTrade`) is incompatible
    /// with privacy mode. The flow functions silently drop the payload.
    #[test]
    fn test_release_drops_next_trade_in_privacy_mode() {
        let next_pk = "02abcdef".to_string();
        let m = release(true, Uuid::new_v4(), 0, Some((next_pk.clone(), 5)));
        let kind = m.get_inner_message_kind();
        assert!(kind.payload.is_none(), "NextTrade payload must be dropped in privacy mode");
    }

    #[test]
    fn test_fiat_sent_drops_next_trade_in_privacy_mode() {
        let next_pk = "02abcdef".to_string();
        let m = fiat_sent(true, Uuid::new_v4(), 0, Some((next_pk.clone(), 5)));
        let kind = m.get_inner_message_kind();
        assert!(kind.payload.is_none(), "NextTrade payload must be dropped in privacy mode");
    }

    #[test]
    fn test_cancel_no_payload() {
        let m = cancel(false, Uuid::new_v4(), 0);
        let kind = m.get_inner_message_kind();
        assert_eq!(kind.action, Action::Cancel);
        assert!(kind.payload.is_none());
    }

    #[test]
    fn test_accept_cancel() {
        let m = accept_cancel(false, Uuid::new_v4(), 0);
        let kind = m.get_inner_message_kind();
        // Client must send Action::Cancel (not CooperativeCancelAccepted,
        // which is server-push only and would be silently dropped by the
        // daemon's catch-all router).
        assert_eq!(kind.action, Action::Cancel);
        assert!(kind.verify());
    }

    #[test]
    fn test_dispute_no_payload() {
        let m = dispute(false, Uuid::new_v4(), 0);
        let kind = m.get_inner_message_kind();
        assert_eq!(kind.action, Action::Dispute);
        assert!(kind.payload.is_none());
    }

    #[test]
    fn test_rate_user_valid_range() {
        for r in 1..=5u8 {
            let m = rate_user(false, Uuid::new_v4(), 0, r).unwrap();
            let kind = m.get_inner_message_kind();
            assert_eq!(kind.action, Action::RateUser);
            match kind.payload.as_ref().unwrap() {
                Payload::RatingUser(v) => assert_eq!(*v, r),
                _ => panic!("expected RatingUser"),
            }
        }
    }

    #[test]
    fn test_rate_user_rejects_out_of_range() {
        assert!(rate_user(false, Uuid::new_v4(), 0, 0).is_err());
        assert!(rate_user(false, Uuid::new_v4(), 0, 6).is_err());
    }

    #[test]
    fn test_new_order_carries_small_order() {
        let order = SmallOrder::new(
            None,
            Some(mostro_core::order::Kind::Sell),
            Some(Status::Pending),
            100_000,
            "eur".to_string(),
            None,
            None,
            100,
            "SEPA".to_string(),
            1,
            None,
            None,
            None,
            None,
            None,
        );
        let m = new_order(false, order.clone(), 0);
        let kind = m.get_inner_message_kind();
        assert_eq!(kind.action, Action::NewOrder);
        assert!(matches!(kind.payload, Some(Payload::Order(_))));
    }

    #[test]
    fn test_restore_session_is_valid() {
        let m = restore_session();
        assert!(matches!(m, Message::Restore(_)));
        assert!(m.verify());
        let first_id = m.get_inner_message_kind().request_id;
        assert!(
            first_id.is_some(),
            "restore_session must carry a request_id so CantDo replies correlate for fast-fail"
        );
        let m2 = restore_session();
        assert_ne!(first_id, m2.get_inner_message_kind().request_id);
    }

    #[test]
    fn test_last_trade_index_is_valid() {
        let m = last_trade_index();
        assert!(matches!(m, Message::Restore(_)));
        let kind = m.get_inner_message_kind();
        assert_eq!(kind.action, Action::LastTradeIndex);
        assert!(kind.payload.is_none());
        assert!(kind.verify());
    }

    #[test]
    fn test_send_dm_carries_text() {
        let m = send_dm("hello".to_string());
        let kind = m.get_inner_message_kind();
        assert_eq!(kind.action, Action::SendDm);
        match kind.payload.as_ref().unwrap() {
            Payload::TextMessage(s) => assert_eq!(s, "hello"),
            _ => panic!("expected TextMessage"),
        }
    }

    #[test]
    fn test_request_id_is_monotonic() {
        let a = next_request_id();
        let b = next_request_id();
        assert!(b > a);
    }

    #[test]
    fn test_validate_invoice_empty() {
        assert!(validate_invoice("").is_err());
        assert!(validate_invoice("  ").is_err());
    }

    #[test]
    fn test_validate_invoice_garbage() {
        assert!(validate_invoice("not-an-invoice").is_err());
        assert!(validate_invoice("lnbc123").is_err());
    }

    #[test]
    fn test_validate_invoice_ln_address() {
        assert!(validate_invoice("user@domain.com").is_ok());
        assert!(validate_invoice("satoshi@getalby.com").is_ok());
    }

    #[test]
    fn test_validate_invoice_bad_ln_address() {
        assert!(validate_invoice("@domain.com").is_err());
        assert!(validate_invoice("user@").is_err());
    }

    // ── Phase 4: admin builders ───────────────────────────────────────────

    #[test]
    fn test_admin_take_dispute_is_valid() {
        let id = uuid::Uuid::new_v4();
        let m = admin_take_dispute(id);
        assert!(matches!(m, Message::Dispute(_)));
        let kind = m.get_inner_message_kind();
        assert_eq!(kind.action, Action::AdminTakeDispute);
        assert_eq!(kind.id, Some(id));
        assert!(kind.payload.is_none());
        assert!(kind.verify());
    }

    #[test]
    fn test_admin_settle_release_has_null_payload() {
        let id = uuid::Uuid::new_v4();
        let m = admin_settle(id, BondSlash::None);
        let kind = m.get_inner_message_kind();
        assert_eq!(kind.action, Action::AdminSettle);
        // Release-by-default → payload null (neither side slashed).
        assert!(kind.payload.is_none());
    }

    #[test]
    fn test_admin_settle_slash_both_carries_resolution() {
        let id = uuid::Uuid::new_v4();
        let m = admin_settle(id, BondSlash::Both);
        let kind = m.get_inner_message_kind();
        assert_eq!(kind.action, Action::AdminSettle);
        match &kind.payload {
            Some(Payload::BondResolution(br)) => {
                assert!(br.slash_seller);
                assert!(br.slash_buyer);
            }
            other => panic!("expected BondResolution, got {other:?}"),
        }
    }

    #[test]
    fn test_admin_cancel_slash_seller_only() {
        let id = uuid::Uuid::new_v4();
        let m = admin_cancel(id, BondSlash::Seller);
        let kind = m.get_inner_message_kind();
        assert_eq!(kind.action, Action::AdminCancel);
        match &kind.payload {
            Some(Payload::BondResolution(br)) => {
                assert!(br.slash_seller);
                assert!(!br.slash_buyer);
            }
            other => panic!("expected BondResolution, got {other:?}"),
        }
    }

    #[test]
    fn test_admin_cancel_slash_buyer_only() {
        let id = uuid::Uuid::new_v4();
        let m = admin_cancel(id, BondSlash::Buyer);
        let kind = m.get_inner_message_kind();
        assert_eq!(kind.action, Action::AdminCancel);
        match &kind.payload {
            Some(Payload::BondResolution(br)) => {
                assert!(!br.slash_seller);
                assert!(br.slash_buyer);
            }
            other => panic!("expected BondResolution, got {other:?}"),
        }
    }

    #[test]
    fn test_take_sell_without_invoice_with_range_amount_emits_amount_payload() {
        let id = uuid::Uuid::new_v4();
        let m = take_sell(false, id, 3, None, Some(50));
        let kind = m.get_inner_message_kind();
        assert_eq!(kind.action, Action::TakeSell);
        assert!(
            matches!(kind.payload, Some(Payload::Amount(50))),
            "expected Payload::Amount(50), got {:?}",
            kind.payload
        );
    }

    #[test]
    fn test_validate_add_invoice_sats_gross_net_and_mismatch() {
        // Zero-amount invoices always pass
        assert!(validate_add_invoice_sats(0, 100_000, Some(0.006)).is_ok());
        // On a fee-charging daemon, gross amount is rejected by mostrod (must be net or 0)
        assert!(validate_add_invoice_sats(100_000, 100_000, Some(0.006)).is_err());
        // On a zero-fee daemon, exact gross amount passes
        assert!(validate_add_invoice_sats(100_000, 100_000, Some(0.0)).is_ok());
        // Net of split fee (0.6% total => 0.3% buyer half = 300 sats => 99,700) passes
        assert!(validate_add_invoice_sats(99_700, 100_000, Some(0.006)).is_ok());
        // Way off amount fails
        assert!(validate_add_invoice_sats(50_000, 100_000, Some(0.006)).is_err());
    }

    #[test]
    fn test_validate_add_invoice_exact_net_sats_zero_tolerance() {
        // Zero-amount invoices always pass.
        assert!(validate_add_invoice_exact_net_sats(0, 99_700).is_ok());
        // Exact net match passes.
        assert!(validate_add_invoice_exact_net_sats(99_700, 99_700).is_ok());
        // Even 1-sat drift, double-deducted net (99_401), or gross (100_000) must fail.
        assert!(validate_add_invoice_exact_net_sats(99_699, 99_700).is_err());
        assert!(validate_add_invoice_exact_net_sats(99_701, 99_700).is_err());
        assert!(validate_add_invoice_exact_net_sats(99_401, 99_700).is_err());
        assert!(validate_add_invoice_exact_net_sats(100_000, 99_700).is_err());
    }

    #[test]
    fn test_user_info_and_admin_order_info_builders() {
        let ui = user_info();
        assert!(matches!(ui, Message::Restore(_)));
        assert_eq!(ui.get_inner_message_kind().action, Action::UserInfo);
        assert!(ui.verify());

        let oid = uuid::Uuid::new_v4();
        let oi = admin_order_info(oid);
        assert!(matches!(oi, Message::Order(_)));
        assert_eq!(oi.get_inner_message_kind().action, Action::AdminOrderInfo);
        assert_eq!(oi.get_inner_message_kind().id, Some(oid));
        assert!(oi.verify());
    }

    #[test]
    fn test_expected_buyer_net_sats_and_v20_5_builders() {
        assert_eq!(expected_buyer_net_sats(100_000, Some(0.006)), 99_700);
        assert_eq!(expected_buyer_net_sats(100_000, None), 100_000);
        assert_eq!(expected_buyer_net_sats(0, Some(0.006)), 0);

        let oid = Uuid::new_v4();
        assert!(declare_payer(false, oid, 1, "not-a-hash".to_string()).is_err());
        let valid_hash = "ab".repeat(32);
        let decl = declare_payer(false, oid, 1, valid_hash.clone()).unwrap();
        assert_eq!(decl.get_inner_message_kind().action, Action::DeclarePayer);

        let ph = query_payment_history(false, oid, 1);
        assert_eq!(ph.get_inner_message_kind().action, Action::PaymentHistory);
        assert!(ph.get_inner_message_kind().payload.is_none());

        let exp = export_reputation("cc".repeat(32), None);
        assert!(matches!(exp, Message::Order(_)));
        assert_eq!(
            exp.get_inner_message_kind().action,
            Action::ExportReputation
        );

        let imp = import_reputation("{}".to_string());
        assert!(matches!(imp, Message::Order(_)));
        assert_eq!(
            imp.get_inner_message_kind().action,
            Action::ImportReputation
        );

        let rot = rotate_trade_pubkey(oid);
        assert_eq!(rot.get_inner_message_kind().action, Action::TradePubkey);
        assert_eq!(rot.get_inner_message_kind().id, Some(oid));

        let cashu_proof = CashuLockProof::new(
            "cashuBtest".to_string(),
            "https://mint.example.com".to_string(),
            "aa".repeat(32),
            "bb".repeat(32),
            "cc".repeat(32),
        );
        let cashu = add_cashu_escrow(false, oid, 2, cashu_proof);
        assert_eq!(cashu.get_inner_message_kind().action, Action::AddCashuEscrow);
        assert!(matches!(
            cashu.get_inner_message_kind().payload,
            Some(Payload::CashuLockProof(_))
        ));

        let solver_msg = admin_add_solver("npub1test".to_string(), SolverPermission::ReadWrite);
        assert!(
            solver_msg.get_inner_message_kind().request_id.is_some(),
            "admin_add_solver must stamp a request_id for reply correlation"
        );
    }

    #[test]
    fn test_validate_invoice_for_node_full_accepts_lnurl_and_ln_address() {
        let nets = vec!["mainnet".to_string()];
        assert!(
            validate_invoice_for_node_full("alice@wallet.example", None, None, &nets, Some(3600), Some(1000), 1_700_000_000).is_ok()
        );
        assert!(
            validate_invoice_for_node_full(
                "lnurl1dp68gurn8ghj7um9wfmxjcm99e3k7mf0v9cxj0m385ekvcenxc6r2c35xvukxefcv5mkvv34x5ekzd3ev56nyd3hxqurzepexejxxepnxscrvwfnv9nxzcn9xq6xyefhvgcxxcmyxymnserxfq5fns",
                None,
                None,
                &nets,
                Some(3600),
                Some(1000),
                1_700_000_000
            )
            .is_ok()
        );
        assert!(
            validate_invoice_for_node_full("lnurl1short", None, None, &nets, Some(3600), Some(1000), 1_700_000_000).is_err()
        );
        assert!(
            validate_invoice_for_node_full("", None, None, &nets, Some(3600), Some(1000), 1_700_000_000).is_err()
        );
    }

    #[test]
    fn test_normalize_payment_request_strips_lightning_scheme_and_rejects_sub_sat_msats() {
        assert_eq!(
            normalize_payment_request("  LIGHTNING:lnbc100n1test  "),
            "lnbc100n1test"
        );
        assert_eq!(
            normalize_payment_request("lightning://lnbc100n1test"),
            "lnbc100n1test"
        );
        assert_eq!(
            normalize_payment_request("alice@wallet.example"),
            "alice@wallet.example"
        );

        // Construct a real BOLT-11 with fractional sub-satoshi msats (10,000,500 msat).
        use bitcoin::hashes::{sha256::Hash as Sha256, Hash as _};
        use lightning_invoice::{Currency, InvoiceBuilder, PaymentSecret};
        let sk = bitcoin::secp256k1::SecretKey::from_slice(&[0x22; 32]).unwrap();
        let secp = bitcoin::secp256k1::Secp256k1::new();
        let now = 1_700_000_000u64;
        let sub_sat_inv = InvoiceBuilder::new(Currency::Bitcoin)
            .description("sub-sat test".into())
            .payment_hash(Sha256::hash(b"sub-sat-test"))
            .payment_secret(PaymentSecret([0x55; 32]))
            .duration_since_epoch(std::time::Duration::from_secs(now))
            .expiry_time(std::time::Duration::from_secs(7200))
            .min_final_cltv_expiry_delta(144)
            .amount_milli_satoshis(10_000_500)
            .build_raw()
            .unwrap()
            .sign(|msg| Ok::<_, ()>(secp.sign_ecdsa_recoverable(msg, &sk)))
            .unwrap()
            .to_string();
        let nets = vec!["mainnet".to_string()];
        let err = validate_invoice_for_node_full(
            &format!("lightning:{sub_sat_inv}"),
            Some(10_000),
            Some(0.0),
            &nets,
            Some(3600),
            Some(1000),
            now,
        )
        .unwrap_err();
        assert!(err.contains("sub-satoshi"), "unexpected error: {err}");
    }

    #[test]
    fn normalize_payment_request_handles_multibyte_utf8_without_panic() {
        // Multi-byte char crossing byte index 10 must not panic.
        assert_eq!(normalize_payment_request("lightnin🦀lnbc"), "lightnin🦀lnbc");
        assert_eq!(normalize_payment_request("éééééééééé"), "éééééééééé");
    }

    #[test]
    fn validate_invoice_supports_simnet_cltv_warning_and_rejects_ssrf_targets() {
        use bitcoin::hashes::{sha256::Hash as Sha256, Hash as _};
        use lightning_invoice::{Currency, InvoiceBuilder, PaymentSecret};

        let sk = bitcoin::secp256k1::SecretKey::from_slice(&[0x33; 32]).unwrap();
        let secp = bitcoin::secp256k1::Secp256k1::new();
        let now = 1_750_000_000u64;

        let build_inv = |currency: Currency, cltv: u64| -> String {
            InvoiceBuilder::new(currency)
                .description("simnet cltv test".into())
                .payment_hash(Sha256::hash(b"simnet-cltv-test"))
                .payment_secret(PaymentSecret([0x66; 32]))
                .duration_since_epoch(std::time::Duration::from_secs(now))
                .expiry_time(std::time::Duration::from_secs(7200))
                .min_final_cltv_expiry_delta(cltv)
                .amount_milli_satoshis(10_000_000)
                .build_raw()
                .unwrap()
                .sign(|msg| Ok::<_, ()>(secp.sign_ecdsa_recoverable(msg, &sk)))
                .unwrap()
                .to_string()
        };

        // Simnet (`lnsb...`) passes on simnet daemon and fails on mainnet daemon.
        let simnet_inv = build_inv(Currency::Simnet, 144);
        assert!(simnet_inv.to_ascii_lowercase().starts_with("lnsb"));
        assert!(
            validate_invoice_for_node_full(
                &simnet_inv,
                Some(10_000),
                Some(0.0),
                &["simnet".to_string()],
                Some(3600),
                Some(1000),
                now,
            )
            .is_ok()
        );
        assert!(
            validate_invoice_for_node_full(
                &simnet_inv,
                Some(10_000),
                Some(0.0),
                &["mainnet".to_string()],
                Some(3600),
                Some(1000),
                now,
            )
            .is_err()
        );

        // CLTV expiry warning fires strictly when `min_final_cltv_expiry_delta > 144`.
        assert!(bolt11_cltv_expiry_warning(&simnet_inv).is_none());
        let high_cltv_inv = build_inv(Currency::Bitcoin, 145);
        let warn = bolt11_cltv_expiry_warning(&high_cltv_inv).expect("cltv 145 must warn");
        assert!(warn.contains("145") && warn.contains("144"));

        // Private/SSRF Lightning Addresses and invalid Bech32 LNURLs must fail offline.
        let nets = vec!["mainnet".to_string()];
        for bad in [
            "user@127.0.0.1",
            "user@169.254.169.254",
            "user@10.0.0.1",
            "user@localhost",
            "user@mint.local",
            "user name@example.com",
            "lnurl1notvalidbech32checksum000000",
        ] {
            assert!(
                validate_invoice_for_node_full(bad, None, None, &nets, Some(3600), Some(1000), now)
                    .is_err(),
                "expected offline rejection for {bad}"
            );
        }
    }
}
