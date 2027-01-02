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

/// Inputs for resolving the daemon-matched anti-abuse bond notional in satoshis.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BondNotionalInput {
    /// True for maker bonds (`WaitingMakerBond` / `TradeRole::Maker`);
    /// false for taker bonds (`WaitingTakerBond` / `TradeRole::Taker`).
    pub is_maker: bool,
    /// True when the order is a fiat range order (`min_fiat`..`max_fiat`).
    pub is_range: bool,
    /// Explicit fixed-price satoshi amount from the order book (`order.amount > 0`
    /// on a non-range order). Never overridden by live spot price.
    pub fixed_price_sats: Option<u64>,
    /// Known satoshi amount on the trade (`trade.sats_amount`).
    pub sats_amount: Option<u64>,
    /// Single-order fiat amount or taker's chosen range slice (never `max_fiat`).
    pub fiat_amount: Option<f64>,
    /// Upper fiat bound for a range order (used strictly for maker bonds).
    pub max_fiat: Option<f64>,
    /// Signed order premium percentage (applied to taker market/range-slice bonds;
    /// ignored for maker bonds where the daemon always uses `premium = 0`).
    pub premium: f64,
    /// Live spot BTC price in the order's fiat currency, if available.
    pub spot_btc_price: Option<f64>,
}

/// Resolve the role-aware anti-abuse bond notional in satoshis matching Mostro daemon rules:
/// - **Maker bond** (`mostro/src/util.rs::maker_bond_notional_sats`):
///   1. Range order (`is_range && max_fiat > 0`): `sats_from_fiat_with_premium(max_fiat, spot, 0.0)` (`premium = 0`).
///   2. Fixed-price non-range (`fixed_price_sats` or `sats_amount > 0`): `sats` directly (never live spot).
///   3. Market-priced single: `sats_from_fiat_with_premium(fiat_amount, spot, 0.0)` (`premium = 0`).
/// - **Taker bond** (`mostro/src/app/bond/flow.rs`, `take_buy.rs`, `take_sell.rs`):
///   1. Fixed-price non-range (`!is_range && (fixed_price_sats or sats_amount) > 0`): `sats` directly.
///   2. Market-priced or range-slice: `sats_from_fiat_with_premium(fiat_amount, spot, premium)`
///      (strictly using the taker's chosen slice `fiat_amount`, never `max_fiat`, and applying `premium`).
pub fn resolve_mostro_bond_notional_sats(input: BondNotionalInput) -> Option<u64> {
    let spot = input.spot_btc_price.filter(|&p| p.is_finite() && p > 0.0);
    let fixed_or_sats = input
        .fixed_price_sats
        .filter(|&s| s > 0)
        .or_else(|| input.sats_amount.filter(|&s| s > 0));
    let single_fiat = input.fiat_amount.filter(|&f| f.is_finite() && f > 0.0);
    let max_fiat = input.max_fiat.filter(|&f| f.is_finite() && f > 0.0);

    if input.is_maker {
        if input.is_range
            && let Some(mf) = max_fiat
        {
            return spot.and_then(|s| sats_from_fiat_with_premium(mf, s, 0.0));
        }
        if let Some(sats) = fixed_or_sats {
            return Some(sats);
        }
        single_fiat.and_then(|fa| spot.and_then(|s| sats_from_fiat_with_premium(fa, s, 0.0)))
    } else {
        if !input.is_range
            && let Some(sats) = fixed_or_sats
        {
            return Some(sats);
        }
        if let (Some(fa), Some(s)) = (single_fiat, spot) {
            return sats_from_fiat_with_premium(fa, s, input.premium);
        }
        input.sats_amount.filter(|&s| s > 0)
    }
}

/// Daemon-exact anti-abuse bond calculation matching `mostro/src/app/bond/math.rs::compute_bond_amount`:
/// - Uses `.round()` (never `.ceil()`) and never adds `order.fee`.
/// - Returns `base_amount_sats` when `order_amount_sats == 0` or `bond_amount_pct` is `None` / `<= 0.0`.
/// - Otherwise returns `((order_amount_sats as f64) * pct).round().max(base_amount_sats)`.
pub fn compute_mostro_bond_amount(
    order_amount_sats: u64,
    bond_amount_pct: Option<f64>,
    bond_base_amount_sats: Option<u64>,
) -> u64 {
    let base = bond_base_amount_sats.unwrap_or(0);
    let Some(pct) = bond_amount_pct.filter(|p| p.is_finite() && *p > 0.0 && *p <= 1.0) else {
        return base;
    };
    if order_amount_sats == 0 {
        return base;
    }
    let pct_sats = ((order_amount_sats as f64) * pct).round() as u64;
    pct_sats.max(base)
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

    #[test]
    fn bond_notional_and_math_match_daemon_for_maker_and_taker() {
        // Maker range order uses `max_fiat` at spot with premium = 0 (ignoring non-zero premium).
        let maker_range = resolve_mostro_bond_notional_sats(BondNotionalInput {
            is_maker: true,
            is_range: true,
            fixed_price_sats: None,
            sats_amount: None,
            fiat_amount: Some(50.0),
            max_fiat: Some(500.0),
            premium: -20.0,
            spot_btc_price: Some(100_000.0),
        });
        assert_eq!(maker_range, Some(500_000));

        // Maker fixed-price non-range order uses `sats_amount` directly, never overridden by live spot.
        let maker_fixed = resolve_mostro_bond_notional_sats(BondNotionalInput {
            is_maker: true,
            is_range: false,
            fixed_price_sats: Some(160_000),
            sats_amount: Some(160_000),
            fiat_amount: Some(100.0),
            max_fiat: None,
            premium: 0.0,
            spot_btc_price: Some(100_000.0),
        });
        assert_eq!(maker_fixed, Some(160_000));

        // Maker market-priced single order uses `fiat_amount` with premium = 0.
        let maker_market = resolve_mostro_bond_notional_sats(BondNotionalInput {
            is_maker: true,
            is_range: false,
            fixed_price_sats: None,
            sats_amount: None,
            fiat_amount: Some(100.0),
            max_fiat: None,
            premium: -20.0,
            spot_btc_price: Some(100_000.0),
        });
        assert_eq!(maker_market, Some(100_000));

        // Taker range-slice bond MUST use taker's slice (`fiat_amount = 50`, NEVER `max_fiat = 500`)
        // AND apply `premium = -20%` (50k * 1.20 = 60,000 sats).
        let taker_slice = resolve_mostro_bond_notional_sats(BondNotionalInput {
            is_maker: false,
            is_range: true,
            fixed_price_sats: None,
            sats_amount: Some(50_000),
            fiat_amount: Some(50.0),
            max_fiat: Some(500.0),
            premium: -20.0,
            spot_btc_price: Some(100_000.0),
        });
        assert_eq!(taker_slice, Some(60_000));

        // Taker fixed-price non-range order uses `sats_amount` directly (ignores live spot).
        let taker_fixed = resolve_mostro_bond_notional_sats(BondNotionalInput {
            is_maker: false,
            is_range: false,
            fixed_price_sats: Some(160_000),
            sats_amount: Some(160_000),
            fiat_amount: Some(100.0),
            max_fiat: None,
            premium: 0.0,
            spot_btc_price: Some(100_000.0),
        });
        assert_eq!(taker_fixed, Some(160_000));

        // Daemon `compute_bond_amount` uses `.round()` (100_004 * 0.1 = 10_000.4 -> 10_000, not ceil 10_001).
        assert_eq!(compute_mostro_bond_amount(100_004, Some(0.10), Some(1_000)), 10_000);
        assert_eq!(compute_mostro_bond_amount(100_005, Some(0.10), Some(1_000)), 10_001);
        assert_eq!(compute_mostro_bond_amount(5_000, Some(0.10), Some(1_000)), 1_000);
        assert_eq!(compute_mostro_bond_amount(100_000, Some(0.0), Some(1_500)), 1_500);
        assert_eq!(compute_mostro_bond_amount(100_000, None, Some(1_500)), 1_500);
        assert_eq!(compute_mostro_bond_amount(0, Some(0.10), Some(1_500)), 1_500);
    }
}
