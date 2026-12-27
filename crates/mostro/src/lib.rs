//! Headless Mostro P2P protocol v2 engine for nostr.blue (`mostro-core 0.18.0`).
//!
//! Isolates pure wire-format parsing, kind-14 + legacy kind-1059 chat crypto,
//! ChaCha20-Poly1305 attachment encryption, payer anti-triangulation hashing,
//! Serbero solver DM parsing, and NIP-33 `source` tag routing with zero Dioxus
//! UI dependencies.

pub mod chat;
pub mod encrypted_attachment;
pub mod health;
pub mod helpers;
pub mod next_step;
pub mod nip69;
pub mod observer;
pub mod order_info_audit;
pub mod payer;
pub mod payment_methods;
pub mod payout_verify;
pub mod scruple;
pub mod solver_dm;
pub mod source_tag;

/// Convert a fiat amount to satoshis using Mostro's canonical premium formula
/// (`mostro/src/util.rs:83-90`): `sats = (fiat / spot_price) * 1e8 * (1 - premium / 100)`.
/// A positive premium reduces sats (higher effective BTC price); a negative premium
/// increases sats (discount). Returns `None` for non-positive spot prices or `premium >= 100`.
pub fn sats_from_fiat_with_premium(fiat: f64, spot_price: f64, premium: f64) -> Option<u64> {
    if !fiat.is_finite() || !spot_price.is_finite() || !premium.is_finite() {
        return None;
    }
    if fiat <= 0.0 || spot_price <= 0.0 {
        return None;
    }
    let factor = 1.0 - premium / 100.0;
    if factor <= 0.0 {
        return None;
    }
    let raw = (fiat / spot_price) * 100_000_000.0 * factor;
    if raw.is_finite() && raw > 0.0 {
        Some(raw.round() as u64)
    } else {
        None
    }
}

/// Invert Mostro's canonical premium formula to recover the implied spot BTC price
/// from a fixed-price order (`amount_sats > 0`):
/// since `sats / 1e8 = (fiat / spot) * (1 - premium / 100)`,
/// `spot = (fiat / btc) * (1 - premium / 100)`.
/// Returns `None` for invalid amounts or `premium >= 100`.
pub fn implied_spot_price_from_order(fiat: f64, sats: u64, premium: f64) -> Option<f64> {
    if !fiat.is_finite() || !premium.is_finite() || fiat <= 0.0 || sats == 0 {
        return None;
    }
    let factor = 1.0 - premium / 100.0;
    if factor <= 0.0 {
        return None;
    }
    let btc = sats as f64 / 100_000_000.0;
    let spot = (fiat / btc) * factor;
    if spot.is_finite() && spot > 0.0 {
        Some(spot)
    } else {
        None
    }
}

#[cfg(test)]
mod pricing_tests {
    use super::*;

    #[test]
    fn premium_formula_matches_mostro_daemon_and_inverts_cleanly() {
        // Spot = $100,000, fiat = $100, +5% premium => 100,000 * 0.95 = 95,000 sats
        let sats = sats_from_fiat_with_premium(100.0, 100_000.0, 5.0).unwrap();
        assert_eq!(sats, 95_000);
        let recovered = implied_spot_price_from_order(100.0, sats, 5.0).unwrap();
        assert!((recovered - 100_000.0).abs() < 1.0);

        // -5% discount => 105,000 sats
        let sats_disc = sats_from_fiat_with_premium(100.0, 100_000.0, -5.0).unwrap();
        assert_eq!(sats_disc, 105_000);
        let recovered_disc = implied_spot_price_from_order(100.0, sats_disc, -5.0).unwrap();
        assert!((recovered_disc - 100_000.0).abs() < 1.0);

        // Edge guard: >= +100% premium must return None (never divide by zero / negative)
        assert!(sats_from_fiat_with_premium(100.0, 100_000.0, 100.0).is_none());
        assert!(implied_spot_price_from_order(100.0, 100_000, 100.0).is_none());
    }
}
