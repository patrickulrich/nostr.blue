//! Mostro local notification dispatch.
//!
//! Phase 9: maps Mostro Actions to user-facing notification (title, body)
//! tuples and dispatches them via the platform-appropriate notification API.
//!
//! On web: uses the Web Notifications API (`Notification::new`) when
//! permission is granted. Works for background tabs (notification shows
//! at OS level even when the tab is not focused).
//!
//! On desktop: uses `notify-rust` for native desktop notifications.
//!
//! On mobile: delegates to the Android `NotificationManager` via JNI
//! (stub for now — Phase 10 push notifications cover the mobile case).
//!
//! Honors `p2p_settings::should_notify(action)` per-category toggles.

use crate::stores::mostro::trade_store::Trade;

/// Map a Mostro Action to a notification (title, body) tuple.
///
/// Returns `None` for actions that don't warrant a notification
/// (e.g., `NewOrder` echoes, `Rate`/`RateReceived` informational acks,
/// `CantDo` — those are surfaced via the toast queue instead).
///
/// Note: the caller is responsible for checking
/// `p2p_settings::should_notify(action)` per-category toggles before
/// calling this function. This keeps the mapper testable without a
/// Dioxus runtime.
///
/// Bug #7 fix: the `payload` parameter lets the `PaymentFailed` body
/// include the retry schedule (`payment_attempts` and
/// `payment_retries_interval`) so the user knows what to expect.
pub fn map_action_to_notification(
    action: mostro_core::prelude::Action,
    trade: &Trade,
    payload: Option<&mostro_core::prelude::Payload>,
) -> Option<(String, String)> {
    use mostro_core::prelude::{Action as A, Payload as P};

    let short_id = trade_short_id(&trade.order_id);
    let kind_label = if trade.kind.is_empty() { "" } else { &trade.kind };
    let fiat = if trade.fiat_amount.is_empty() {
        String::new()
    } else {
        format!(" {} {}", trade.fiat_amount, trade.fiat_code)
    };

    let (title, body) = match action {
        A::PayInvoice => (
            "Invoice to pay".into(),
            format!("Pay the hold invoice for your {kind_label} order{fiat} ({short_id})"),
        ),
        A::PayBondInvoice => (
            "Bond to pay".into(),
            format!("Pay the anti-abuse bond for your {kind_label} order ({short_id})"),
        ),
        A::AddInvoice => (
            "Invoice requested".into(),
            format!("Submit your payout invoice for the {kind_label} order ({short_id})"),
        ),
        A::AddBondInvoice => (
            "Bond payout requested".into(),
            format!("Submit a payout invoice to claim your bond share ({short_id})"),
        ),
        A::FiatSentOk => (
            "Fiat sent".into(),
            format!("The buyer marked fiat as sent for your {kind_label} order ({short_id})"),
        ),
        A::Released | A::HoldInvoicePaymentSettled => (
            "Sats released".into(),
            format!("The seller released the escrow for your {kind_label} order ({short_id})"),
        ),
        A::PurchaseCompleted => (
            "Trade completed".into(),
            format!("Your {kind_label} order is complete ({short_id})"),
        ),
        A::Canceled => (
            "Order canceled".into(),
            format!("Order {short_id} was canceled"),
        ),
        A::HoldInvoicePaymentCanceled => {
            if matches!(
                trade.status,
                crate::stores::mostro::trade_store::TradeStatus::FiatSent
                    | crate::stores::mostro::trade_store::TradeStatus::Dispute
            ) {
                (
                    "Urgent: Hold invoice canceled".into(),
                    format!(
                        "The hold invoice for order {short_id} expired or was canceled while fiat was sent or disputed. Open the trade to follow up with the solver."
                    ),
                )
            } else {
                (
                    "Hold invoice canceled".into(),
                    format!("Hold invoice for order {short_id} was canceled"),
                )
            }
        }
        A::CooperativeCancelInitiatedByYou => (
            "Cancel requested".into(),
            format!("Waiting for counterparty to accept your cancel ({short_id})"),
        ),
        A::CooperativeCancelInitiatedByPeer => (
            "Cancel requested by peer".into(),
            format!("The counterparty wants to cancel order {short_id}"),
        ),
        A::CooperativeCancelAccepted => (
            "Cancel accepted".into(),
            format!("Order {short_id} was cooperatively canceled"),
        ),
        A::DisputeInitiatedByYou => (
            "Dispute opened".into(),
            format!("Dispute opened on order {short_id}"),
        ),
        A::DisputeInitiatedByPeer => (
            "Dispute opened by peer".into(),
            format!("Counterparty opened a dispute on order {short_id}"),
        ),
        A::AdminTookDispute => (
            "Solver assigned".into(),
            format!("A solver has been assigned to your dispute ({short_id})"),
        ),
        A::AdminCanceled => (
            "Admin canceled".into(),
            format!("An admin canceled order {short_id}"),
        ),
        A::AdminSettled => (
            "Admin settled".into(),
            format!("An admin settled order {short_id}. Payout is in progress."),
        ),
        A::PaymentFailed => {
            let (reason_hint, retry_info) = match payload {
                Some(P::PaymentFailed(info)) => {
                    let hint = match info.reason {
                        Some(mostro_core::prelude::PaymentFailedReason::PayeeUnreachable) => {
                            " Wallet unreachable — open your wallet and keep it online."
                        }
                        Some(mostro_core::prelude::PaymentFailedReason::NoRoute) => {
                            " No route found — try an invoice from another wallet."
                        }
                        _ => "",
                    };
                    (
                        hint,
                        format!(
                            " Attempt {}, daemon retries in {}s.",
                            info.payment_attempts, info.payment_retries_interval
                        ),
                    )
                }
                _ => ("", String::new()),
            };
            (
                "Payment failed".into(),
                format!(
                    "The payout for order {short_id} failed.{reason_hint} A new invoice may be needed.{retry_info}"
                ),
            )
        }
        A::BuyerTookOrder => (
            "Order taken".into(),
            format!("A buyer took your {kind_label} order ({short_id})"),
        ),
        A::HoldInvoicePaymentAccepted => (
            "Payment accepted".into(),
            format!("Escrow payment accepted for order {short_id}"),
        ),
        A::WaitingSellerToPay => (
            "Waiting for seller".into(),
            format!("Waiting for the seller to pay the hold invoice ({short_id})"),
        ),
        A::WaitingBuyerInvoice => (
            "Waiting for buyer invoice".into(),
            format!("Waiting for the buyer to submit a payout invoice ({short_id})"),
        ),
        A::BondSlashed => (
            "Bond slashed".into(),
            format!("Your bond was slashed on order {short_id}"),
        ),
        A::BondInvoiceAccepted => (
            "Bond payout accepted".into(),
            format!("Your bond payout invoice was accepted ({short_id})"),
        ),
        A::BondPayoutCompleted => (
            "Bond payout received".into(),
            format!("Your bond payout was completed ({short_id})"),
        ),
        A::InvoiceUpdated => (
            "Invoice updated".into(),
            format!("The payout invoice was updated ({short_id})"),
        ),
        A::BuyerInvoiceAccepted => (
            "Invoice accepted".into(),
            format!("Your payout invoice was accepted ({short_id})"),
        ),
        A::Rate => (
            "Rate your counterparty".into(),
            format!("How was your trade? Rate order {short_id}"),
        ),
        A::RateReceived => (
            "Rating received".into(),
            format!("Your counterparty rated order {short_id}"),
        ),
        A::SendDm => (
            "New message".into(),
            format!("New chat message on order {short_id}"),
        ),
        A::TradePubkey => {
            if matches!(payload, Some(P::Peer(_))) {
                (
                    "Counterparty revealed".into(),
                    format!("The counterparty's trade pubkey was disclosed ({short_id})"),
                )
            } else {
                (
                    "Trade key rotated".into(),
                    format!("Your maker trade pubkey was rotated ({short_id})"),
                )
            }
        }
        A::PayerDeclared => (
            "Payer account declared".into(),
            if trade.is_buyer() {
                format!("Your fiat payer commitment was recorded ({short_id})")
            } else {
                format!("Buyer declared their fiat payer account ({short_id})")
            },
        ),
        A::PaymentHistory => (
            "Payer history received".into(),
            format!("Mostro delivered fiat payer history for order {short_id}"),
        ),
        A::ReputationExported => (
            "Reputation exported".into(),
            "Signed portable reputation attestation received from daemon".into(),
        ),
        A::ReputationImported => (
            "Reputation imported".into(),
            "Portable reputation attestation merged on daemon".into(),
        ),
        A::CashuEscrowLocked => (
            "Cashu escrow locked".into(),
            format!("2-of-3 Cashu escrow locked for order {short_id}"),
        ),
        A::CashuPmSignature => (
            "Cashu escrow signature".into(),
            format!("Daemon delivered Cashu escrow signature ({short_id})"),
        ),
        // Actions that don't warrant a notification:
        A::NewOrder
        | A::TakeSell
        | A::TakeBuy
        | A::FiatSent
        | A::Release
        | A::Cancel
        | A::Dispute
        | A::RateUser
        | A::RestoreSession
        | A::LastTradeIndex
        | A::Orders
        | A::CantDo
        | A::AdminTakeDispute
        | A::AdminAddSolver
        | A::AdminCancel
        | A::AdminSettle => return None,
        #[allow(unreachable_patterns)]
        _ => return None,
    };
    Some((title, body))
}

/// Truncate an order ID to a readable short form.
fn trade_short_id(order_id: &str) -> String {
    let char_count = order_id.chars().count();
    if char_count <= 12 {
        order_id.to_string()
    } else {
        let prefix: String = order_id.chars().take(8).collect();
        let suffix: String = order_id.chars().skip(char_count - 4).collect();
        format!("{prefix}…{suffix}")
    }
}

/// Build a structured [`MostroNotification`] for the given action, suitable
/// for pushing into [`notification_store::NOTIFICATIONS`]. Mirrors
/// [`map_action_to_notification`] but captures the order/dispute context
/// so the notifications screen can deep-link the user to the right place.
///
/// Returns `None` for actions that don't warrant a persisted notification
/// (same allow-list as `map_action_to_notification`).
/// Build a structured [`MostroNotification`] for the given action using an
/// optional authoritative Nostr event timestamp (`event_created_at`) so
/// duplicate deliveries across live subscription + backfill collapse to the
/// exact same stable dedup `id`.
pub fn build_notification_at(
    action: mostro_core::prelude::Action,
    trade: &Trade,
    payload: Option<&mostro_core::prelude::Payload>,
    event_created_at: Option<i64>,
) -> Option<super::notification_store::MostroNotification> {
    let action_str = format!("{action:?}");
    let (title, body) = map_action_to_notification(action, trade, payload)?;
    let action_str = to_kebab_case(&action_str);

    let dispute_id = trade.dispute_id.clone();
    let ts = event_created_at.unwrap_or_else(|| crate::platform::timestamp::now_secs() as i64);
    let id = format!("{action_str}-{}-{ts}", trade.order_id);
    Some(super::notification_store::MostroNotification {
        id,
        order_id: Some(trade.order_id.clone()),
        dispute_id,
        daemon_pubkey: trade.daemon_pubkey.clone(),
        action_str,
        title,
        body,
        created_at: ts,
        read_at: None,
    })
}

/// Convert a PascalCase / Debug enum name to kebab-case.
fn to_kebab_case(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && ch.is_uppercase() {
            out.push('-');
        }
        out.push(ch.to_ascii_lowercase());
    }
    out
}

/// Sanitize untrusted counterparty/daemon strings before passing them to OS
/// notification APIs (`M22`): strips ASCII control characters and Unicode
/// bidi/invisible/tag spoofing characters, collapses whitespace, caps length,
/// and escapes Pango/HTML markup characters on desktop (`libnotify`).
pub fn sanitize_os_notification_text(raw: &str, max_chars: usize) -> String {
    let mut cleaned = String::with_capacity(raw.len().min(max_chars.saturating_mul(4)));
    let mut prev_ws = true;
    for ch in raw.chars() {
        let is_bidi_or_invisible = matches!(
            ch,
            '\u{061C}'
                | '\u{180E}'
                | '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{2069}'
                | '\u{FEFF}'
                | '\u{FFF9}'..='\u{FFFB}'
                | '\u{E0000}'..='\u{E007F}'
        );
        if is_bidi_or_invisible {
            continue;
        }
        if ch.is_control() || ch.is_whitespace() {
            if !prev_ws {
                cleaned.push(' ');
                prev_ws = true;
            }
            continue;
        }
        cleaned.push(ch);
        prev_ws = false;
    }
    let trimmed = cleaned.trim();
    let truncated: String = if max_chars == 0 {
        String::new()
    } else {
        let mut chars = trimmed.chars();
        let head: String = chars.by_ref().take(max_chars).collect();
        if chars.next().is_some() {
            let prefix: String = head.chars().take(max_chars.saturating_sub(1)).collect();
            format!("{prefix}…")
        } else {
            head
        }
    };
    #[cfg(feature = "desktop")]
    {
        truncated
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    }
    #[cfg(not(feature = "desktop"))]
    {
        truncated
    }
}

/// Dispatch a local notification via the shared platform notification bridge.
///
/// Honors `MOSTRO_SETTINGS.hide_notification_previews` so sensitive fiat amounts,
/// payment methods, and order IDs are never leaked on lock screens when enabled.
pub fn show_notification(title: &str, body: &str) {
    let (raw_title, raw_body) = if crate::stores::ui::p2p_settings::hide_notification_previews() {
        (
            "Mostro Trade Update",
            "Open nostr.blue to view your trade activity.",
        )
    } else {
        (title, body)
    };
    let os_title = sanitize_os_notification_text(raw_title, 80);
    let os_body = sanitize_os_notification_text(raw_body, 240);
    let now_ts = crate::platform::timestamp::now_secs();
    if let Some(port) = nostrblue_core::lifecycle::mostro_host_port() {
        port.dispatch_trade_os_alert(&os_title, &os_body, now_ts);
    }
}

/// Phase 9.7: request notification permission from the user.
pub fn request_permission() {
    crate::platform::os_notify::request_permission();
}

/// Phase 9.7: check whether notification permission is granted.
pub fn has_notification_permission() -> bool {
    crate::platform::os_notify::has_permission()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stores::mostro::trade_store::tests::default_test_trade;

    #[test]
    fn test_pay_invoice_maps_to_notification() {
        let trade = default_test_trade(crate::stores::mostro::trade_store::TradeStatus::Active);
        let result = map_action_to_notification(
            mostro_core::prelude::Action::PayInvoice,
            &trade,
            None,
        );
        assert!(result.is_some());
        let (title, body) = result.unwrap();
        assert!(title.contains("Invoice"));
        assert!(body.contains("hold invoice"));
    }

    #[test]
    fn test_released_maps_to_notification() {
        let trade = default_test_trade(crate::stores::mostro::trade_store::TradeStatus::FiatSent);
        let result = map_action_to_notification(
            mostro_core::prelude::Action::Released,
            &trade,
            None,
        );
        assert!(result.is_some());
        let (title, _) = result.unwrap();
        assert!(title.contains("released"));
    }

    #[test]
    fn test_new_order_does_not_notify() {
        let trade = default_test_trade(crate::stores::mostro::trade_store::TradeStatus::Pending);
        let result = map_action_to_notification(
            mostro_core::prelude::Action::NewOrder,
            &trade,
            None,
        );
        assert!(result.is_none(), "NewOrder should not produce a notification");
    }

    #[test]
    fn test_cant_do_does_not_notify() {
        let trade = default_test_trade(crate::stores::mostro::trade_store::TradeStatus::Active);
        let result = map_action_to_notification(
            mostro_core::prelude::Action::CantDo,
            &trade,
            None,
        );
        assert!(result.is_none(), "CantDo should not produce a notification (toasts handle it)");
    }

    #[test]
    fn test_bond_slashed_maps_to_notification() {
        let trade = default_test_trade(crate::stores::mostro::trade_store::TradeStatus::Dispute);
        let result = map_action_to_notification(
            mostro_core::prelude::Action::BondSlashed,
            &trade,
            None,
        );
        assert!(result.is_some());
        let (title, _) = result.unwrap();
        assert!(title.contains("Bond slashed"));
    }

    /// Bug #7 regression test: PaymentFailed notification must include
    /// the retry schedule when the payload carries PaymentFailedInfo.
    #[test]
    fn test_payment_failed_includes_retry_schedule() {
        let trade = default_test_trade(crate::stores::mostro::trade_store::TradeStatus::Settled);
        let info = mostro_core::prelude::PaymentFailedInfo::new(3, 120);
        let payload = mostro_core::prelude::Payload::PaymentFailed(info);
        let result = map_action_to_notification(
            mostro_core::prelude::Action::PaymentFailed,
            &trade,
            Some(&payload),
        );
        assert!(result.is_some());
        let (_title, body) = result.unwrap();
        assert!(
            body.contains("Attempt 3"),
            "body must include payment_attempts; got: {body}"
        );
        assert!(
            body.contains("120s"),
            "body must include retries_interval; got: {body}"
        );
    }

    #[test]
    fn test_trade_short_id() {
        assert_eq!(trade_short_id("123e4567-e89b-12d3-a456-426614174000"), "123e4567…4000");
        assert_eq!(trade_short_id("short"), "short");
        assert_eq!(trade_short_id("123456789012"), "123456789012");
        assert_eq!(trade_short_id("1234567890123"), "12345678…0123");
    }

    #[test]
    fn test_sanitize_os_notification_text_strips_bidi_controls_and_caps() {
        let dirty = "Hello\u{202E}World\u{200B}\n\t<b>evil</b> & more";
        let clean = sanitize_os_notification_text(dirty, 80);
        assert!(!clean.contains('\u{202E}'));
        assert!(!clean.contains('\u{200B}'));
        assert!(!clean.contains('\n'));
        #[cfg(feature = "desktop")]
        {
            assert!(clean.contains("&lt;b&gt;evil&lt;/b&gt; &amp; more"), "got: {clean}");
        }
        let long_in = "x".repeat(300);
        let capped = sanitize_os_notification_text(&long_in, 80);
        assert!(capped.chars().count() <= 80);
    }
}
