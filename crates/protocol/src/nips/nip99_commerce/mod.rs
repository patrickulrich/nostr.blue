//! Open Markets / NIP-99 Commerce Protocol Extensions (Pure Rust).
//!
//! Pure parsing, formatting, grouping, verification, quoting, and event-tag builders for:
//! - Exact currency-aware price formatting (sats, BTC, BCH, Scruple, 0- and 2-decimal fiat)
//! - Canonical `ListingStatus` precedence, strict price admission, NIP-92 `imeta` media, and product families
//! - Weight-banded shipping policy tables (`kind 30406` v1/v2) with exact `u128` rational quoting
//! - Atomic NIP-09 deletion tag builders and resolution rules (`kind 5`)
//! - Symmetric lowercase-normalized collection mutual-acknowledgment verification (`kind 30405`)
//! - Round-robin merchant diversity interleaving and geohash 8-neighbor proximity matching
//! - Event Markets v2 (`kind 30409` rosters, organizer-signed `kind 3841` DAG, `kind 30410` assignments)
//! - NIP-17 commerce order / payment receipt wire codecs, order chat, and triage queues (`kinds 14, 16 & 17`)
//! - Multi-asset + fulfillment-lane checkout batch partitioning

pub mod cart_lanes;
pub mod collections;
pub mod countries;
pub mod deletions;
pub mod event_markets;
pub mod family;
pub mod orders_wire;
pub mod product;
pub mod shipping_policy;

pub use cart_lanes::*;
pub use collections::*;
pub use countries::*;
pub use deletions::*;
pub use event_markets::*;
pub use family::*;
pub use orders_wire::*;
pub use product::*;
pub use shipping_policy::*;

use std::collections::{HashMap, VecDeque};

/// NIP-99 Product Listing (addressable).
pub const KIND_PRODUCT: u16 = 30402;
/// Open Markets Product Collection (addressable).
pub const KIND_COLLECTION: u16 = 30405;
/// Open Markets Shipping Option / Policy Table (addressable).
pub const KIND_SHIPPING: u16 = 30406;
/// Open Markets Product Review (addressable).
pub const KIND_REVIEW: u16 = 31555;
/// Event Market Roster (addressable, organizer-authored).
pub const KIND_EVENT_MARKET: u16 = 30409;
/// Event Market Merchant Authorization (immutable DAG transition).
pub const KIND_EVENT_MARKET_AUTH: u16 = 3841;
/// Event Market Occurrence Product Assignment (addressable, deterministic d-tag).
pub const KIND_EVENT_MARKET_ASSIGNMENT: u16 = 30410;
/// NIP-17 Order General Communication rumor kind (`kind 14` with `["subject", order_id]`).
pub const KIND_COMMERCE_CHAT: u16 = 14;
/// NIP-17 Commerce Order Message rumor kind.
pub const KIND_COMMERCE_ORDER_MESSAGE: u16 = 16;
/// NIP-17 Commerce Payment Receipt rumor kind.
pub const KIND_COMMERCE_PAYMENT_RECEIPT: u16 = 17;

/// Maximum safe integer minor-unit amount (21,000,000 BTC/BCH/XSL = 2.1e15 sats/grains).
/// Prevents malicious/extreme floats from saturating integer conversions.
pub const MAX_SAFE_MINOR_UNITS: u64 = 2_100_000_000_000_000;

/// Standard Open Markets protocol namespace marker tag.
pub const WIRE_TAG_OPENMARKETS: &str = "openmarkets";
/// Wire tag for weight-banded shipping policy JSON table on `kind 30406`.
pub const WIRE_TAG_SHIPPING_TABLE: &str = "conduit_shipping_table";
/// Standard `d`-tag for a merchant's weight-banded shipping policy (`kind 30406`).
pub const SHIPPING_POLICY_DTAG: &str = "conduit-shipping-policy";
/// Wire tag for per-product packing allowance / handling adjustments on `kind 30402`.
pub const WIRE_TAG_SHIPPING_ADJUSTMENTS: &str = "conduit_shipping_adjustments";
/// Wire tag for organizer-managed stock pool metadata on `kind 30410`.
pub const WIRE_TAG_STOCK_POOL: &str = "conduit_stock_pool";
/// Wire tag for Event Market organizer fee terms on `kind 30409`.
pub const WIRE_TAG_EVENT_FEE: &str = "conduit_event_fee";
/// Wire tag for structured commerce extension payloads on `kind 16` / `kind 17`.
pub const WIRE_TAG_COMMERCE_EXT: &str = "conduit";
/// Commitment domain label for in-person Event Market pickup receipts.
pub const WIRE_EVENT_RECEIPT_DOMAIN: &str = "conduit-event-receipt";

// ============================================================================
// Exact Currency & Price Formatting
// ============================================================================

/// Format an unsigned integer with comma thousands separators (e.g. `45000` -> `"45,000"`).
pub fn format_int_commas(value: u64) -> String {
    let s = value.to_string();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (idx, &b) in bytes.iter().enumerate() {
        if idx > 0 && (bytes.len() - idx).is_multiple_of(3) {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

/// Format an integer satoshi amount with comma separators and `"sats"` suffix.
pub fn format_sats_exact(sats: u64) -> String {
    if sats == 1 {
        "1 sat".to_string()
    } else {
        format!("{} sats", format_int_commas(sats))
    }
}

/// Optional unambiguous currency symbol prefix for compact price presentation.
pub fn currency_symbol(currency: &str) -> Option<&'static str> {
    match currency.trim().to_ascii_uppercase().as_str() {
        "USD" => Some("$"),
        "EUR" => Some("€"),
        "GBP" => Some("£"),
        "JPY" => Some("¥"),
        "BRL" => Some("R$"),
        "CAD" => Some("CA$"),
        "AUD" => Some("A$"),
        "CHF" => Some("CHF "),
        "MXN" => Some("MX$"),
        "KRW" => Some("₩"),
        "INR" => Some("₹"),
        "TRY" => Some("₺"),
        "XSL" => Some("℈"),
        _ => None,
    }
}

/// Zero-decimal fiat currencies (ISO 4217 minor unit = 0).
pub fn is_zero_decimal_currency(code: &str) -> bool {
    matches!(
        code.trim().to_ascii_uppercase().as_str(),
        "JPY" | "KRW" | "VND" | "CLP" | "IDR" | "HUF" | "ISK" | "PYG" | "UGX" | "RWF"
    )
}

/// Number of fractional decimal digits for a currency code.
pub fn currency_fraction_digits(code: &str) -> u32 {
    match normalize_currency_identity(code).as_str() {
        "SATS" | "MSATS" | "BCH-SAT" | "GRAINS" => 0,
        "BTC" | "BCH" | "XSL" => 8,
        other if is_zero_decimal_currency(other) => 0,
        _ => 2,
    }
}

/// Normalize currency aliases into canonical uppercase wire identities.
pub fn normalize_currency_identity(raw: &str) -> String {
    match raw.trim().to_ascii_uppercase().as_str() {
        "SAT" | "SATS" => "SATS".to_string(),
        "MSAT" | "MSATS" => "MSATS".to_string(),
        "BCH_SAT" | "BCH-SAT" | "BCHSATS" => "BCH-SAT".to_string(),
        "GRAIN" | "GRAINS" => "GRAINS".to_string(),
        other => other.to_string(),
    }
}

/// Returns `true` if `raw` normalizes to a supported canonical currency code:
/// - Known crypto/unit identities: `SATS`, `MSATS`, `BTC`, `BCH`, `BCH-SAT`, `XSL`, `GRAINS`
/// - Valid 3-letter ASCII uppercase ISO-4217 code (e.g. `USD`, `EUR`, `JPY`).
pub fn is_valid_currency_code(raw: &str) -> bool {
    let norm = normalize_currency_identity(raw);
    if norm.is_empty() {
        return false;
    }
    if matches!(
        norm.as_str(),
        "SATS" | "MSATS" | "BTC" | "BCH" | "BCH-SAT" | "XSL" | "GRAINS"
    ) {
        return true;
    }
    norm.len() == 3 && norm.bytes().all(|b| b.is_ascii_uppercase())
}

/// Returns `true` if `s` is a canonical non-negative base-10 decimal (`0` or `[1-9]\d*(.\d+)?`).
pub fn is_canonical_non_negative_decimal(s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    let (whole, frac) = match s.split_once('.') {
        Some((w, f)) => (w, Some(f)),
        None => (s, None),
    };
    let whole_ok = whole == "0"
        || (!whole.is_empty()
            && !whole.starts_with('0')
            && whole.bytes().all(|b| b.is_ascii_digit()));
    let frac_ok = match frac {
        None => true,
        Some(f) => !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()),
    };
    whole_ok && frac_ok
}

/// Strictly validate a decimal price string against `currency`'s canonical code
/// and minor-unit precision:
/// - Rejects invalid currency codes, `NaN`, `Infinity`, negative numbers, and
///   scientific notation
/// - Rejects fractional satoshis / grains / zero-decimal fiat (`SAT`/`SATS`/`JPY`/etc.)
/// - Rejects sub-sat BTC/BCH/XSL (more than 8 significant fractional digits)
/// - Rejects sub-cent 2-decimal fiat (more than 2 significant fractional digits)
/// - Rejects values exceeding [`MAX_SAFE_MINOR_UNITS`].
pub fn validate_decimal_precision_for_currency(
    raw_decimal: &str,
    currency: &str,
) -> Result<f64, String> {
    let trimmed = raw_decimal.trim();
    if !is_valid_currency_code(currency) {
        return Err(format!("Unsupported or malformed currency code: '{currency}'"));
    }
    if !is_canonical_non_negative_decimal(trimmed) {
        return Err(format!("Malformed non-negative decimal: '{trimmed}'"));
    }
    let max_frac = currency_fraction_digits(currency) as usize;
    if let Some((_, frac)) = trimmed.split_once('.') {
        let sig_frac = frac.trim_end_matches('0');
        if sig_frac.len() > max_frac {
            return Err(format!(
                "Amount '{trimmed}' exceeds {max_frac} decimal places for {currency}"
            ));
        }
    }
    let amount: f64 = trimmed
        .parse()
        .map_err(|_| format!("Invalid decimal number: '{trimmed}'"))?;
    validate_amount_for_currency(amount, currency)?;
    Ok(amount)
}

/// Validate a numeric `f64` amount against `currency`'s canonical code and
/// minor-unit precision, returning exact minor units (`u64`) on success.
pub fn validate_amount_for_currency(amount: f64, currency: &str) -> Result<u64, String> {
    if !is_valid_currency_code(currency) {
        return Err(format!("Unsupported or malformed currency code: '{currency}'"));
    }
    if !amount.is_finite() || amount < 0.0 {
        return Err("Amount must be finite and non-negative".to_string());
    }
    let max_frac = currency_fraction_digits(currency);
    let scale = 10_f64.powi(max_frac as i32);
    let scaled = amount * scale;
    let rounded = scaled.round();
    if !rounded.is_finite() || rounded < 0.0 || rounded > MAX_SAFE_MINOR_UNITS as f64 {
        return Err("Amount exceeds maximum safe range".to_string());
    }
    if (scaled - rounded).abs() > 1e-6 {
        return Err(format!(
            "Amount {amount} exceeds {max_frac} decimal places for {currency}"
        ));
    }
    Ok(rounded as u64)
}

/// Format a listing price accurately in its native currency without rounding
/// sub-cent BTC values to `"0.00 BTC"`.
pub fn format_market_price(amount: f64, currency: &str) -> String {
    if !amount.is_finite() || amount < 0.0 {
        return format!("0 {}", currency.trim().to_ascii_uppercase());
    }
    let code = currency.trim().to_ascii_uppercase();
    if code == "SATS" || code == "SAT" {
        return format_sats_exact(amount.round() as u64);
    }
    if code == "BTC" {
        let formatted = format!("{amount:.8}");
        let trimmed = formatted.trim_end_matches('0').trim_end_matches('.');
        return format!("{trimmed} BTC");
    }
    if code == "BCH-SAT" || code == "BCH_SAT" {
        let bch_sats = amount.round() as u64;
        return if bch_sats == 1 {
            "1 BCH sat".to_string()
        } else {
            format!("{} BCH sats", format_int_commas(bch_sats))
        };
    }
    if code == "BCH" {
        let bch_sats = (amount * 100_000_000.0).round() as u64;
        return format!("{} BCH", crate::bch_tips::format_bch_number(bch_sats));
    }
    if code == "GRAINS" || code == "GRAIN" {
        let grains = amount.round() as u64;
        return if grains == 1 {
            "1 grain".to_string()
        } else {
            format!("{} grains", format_int_commas(grains))
        };
    }
    if code == "XSL" {
        let formatted = format!("{amount:.8}");
        let trimmed = formatted.trim_end_matches('0').trim_end_matches('.');
        return format!("{trimmed} XSL");
    }
    if is_zero_decimal_currency(&code) {
        let whole = format_int_commas(amount.round() as u64);
        return match currency_symbol(&code) {
            Some(sym) => format!("{sym}{whole} {code}"),
            None => format!("{whole} {code}"),
        };
    }

    let cents = (amount * 100.0).round() as u64;
    let whole = format_int_commas(cents / 100);
    let frac = cents % 100;
    let number = format!("{whole}.{frac:02}");
    match currency_symbol(&code) {
        Some(sym) => format!("{sym}{number} {code}"),
        None => format!("{number} {code}"),
    }
}

/// Compact price label for dense cards (e.g. `"$29.00"`, `"45,000 sats"`, `"0.001 BTC"`).
pub fn format_market_price_compact(amount: f64, currency: &str) -> String {
    if !amount.is_finite() || amount < 0.0 {
        return "0".to_string();
    }
    let code = currency.trim().to_ascii_uppercase();
    if code == "SATS" || code == "SAT" {
        return format_sats_exact(amount.round() as u64);
    }
    if code == "BTC" {
        let formatted = format!("{amount:.8}");
        let trimmed = formatted.trim_end_matches('0').trim_end_matches('.');
        return format!("{trimmed} BTC");
    }
    if code == "BCH-SAT" || code == "BCH_SAT" {
        let bch_sats = amount.round() as u64;
        return if bch_sats >= crate::bch_tips::BCH_SATS_PER_BCH / 1000 {
            format!("{} BCH", crate::bch_tips::format_bch_number(bch_sats))
        } else if bch_sats == 1 {
            "1 BCH sat".to_string()
        } else {
            format!("{} BCH sats", format_int_commas(bch_sats))
        };
    }
    if code == "BCH" {
        let bch_sats = (amount * 100_000_000.0).round() as u64;
        return format!("{} BCH", crate::bch_tips::format_bch_number(bch_sats));
    }
    if code == "GRAINS" || code == "GRAIN" {
        let grains = amount.round() as u64;
        return if grains == 1 {
            "1 grain".to_string()
        } else {
            format!("{} grains", format_int_commas(grains))
        };
    }
    if code == "XSL" {
        let formatted = format!("{amount:.8}");
        let trimmed = formatted.trim_end_matches('0').trim_end_matches('.');
        return format!("{trimmed} XSL");
    }
    if is_zero_decimal_currency(&code) {
        let whole = format_int_commas(amount.round() as u64);
        return match currency_symbol(&code) {
            Some(sym) => format!("{sym}{whole}"),
            None => format!("{whole} {code}"),
        };
    }
    let cents = (amount * 100.0).round() as u64;
    let whole = format_int_commas(cents / 100);
    let frac = cents % 100;
    let number = format!("{whole}.{frac:02}");
    match currency_symbol(&code) {
        Some(sym) => format!("{sym}{number}"),
        None => format!("{number} {code}"),
    }
}

// ============================================================================
// Round-Robin Merchant Diversity Ordering
// ============================================================================

/// Interleave items across merchants in round-robin passes so no single prolific
/// seller floods the top of a discovery grid, while preserving each merchant's
/// internal priority order.
pub fn interleave_by_merchant<T, F>(items: Vec<T>, max_per_round: usize, merchant_key: F) -> Vec<T>
where
    F: Fn(&T) -> String,
{
    let per_round = max_per_round.max(1);
    let mut merchant_order: Vec<String> = Vec::new();
    let mut buckets: HashMap<String, VecDeque<T>> = HashMap::new();

    for item in items {
        let key = merchant_key(&item);
        if !buckets.contains_key(&key) {
            merchant_order.push(key.clone());
        }
        buckets.entry(key).or_default().push_back(item);
    }

    let mut out = Vec::new();
    let mut remaining = true;
    while remaining {
        remaining = false;
        for merchant in &merchant_order {
            if let Some(queue) = buckets.get_mut(merchant) {
                for _ in 0..per_round {
                    if let Some(item) = queue.pop_front() {
                        out.push(item);
                    } else {
                        break;
                    }
                }
                if !queue.is_empty() {
                    remaining = true;
                }
            }
        }
    }
    out
}

/// 60-day rolling merchant-diverse browse ordering: within the recent window,
/// interleave by merchant so fresh storefronts surface fairly; older catalog
/// items follow in round-robin order afterwards.
pub fn diversify_merchant_product_order<T, F, TTs>(
    items: Vec<T>,
    now_secs: u64,
    merchant_key: F,
    created_at: TTs,
) -> Vec<T>
where
    F: Fn(&T) -> String,
    TTs: Fn(&T) -> u64,
{
    const ROLLING_WINDOW_SECS: u64 = 60 * 24 * 60 * 60;
    let cutoff = now_secs.saturating_sub(ROLLING_WINDOW_SECS);
    let (recent, older): (Vec<T>, Vec<T>) = items
        .into_iter()
        .partition(|item| created_at(item) >= cutoff);
    let mut out = interleave_by_merchant(recent, 1, &merchant_key);
    out.extend(interleave_by_merchant(older, 1, &merchant_key));
    out
}

// ============================================================================
// Geohash Proximity Matching (Center + 8 Neighbor Cells)
// ============================================================================

/// Expand a geohash prefix (e.g. `"9q8y"`) into the center cell plus its 8
/// surrounding neighbor cells so proximity filters don't drop listings across
/// geohash boundaries.
pub fn geohash_search_cells(center_prefix: &str, precision: usize) -> Vec<String> {
    let clean: String = center_prefix
        .trim()
        .to_ascii_lowercase()
        .chars()
        .take(precision.clamp(1, 9))
        .collect();
    if clean.is_empty() {
        return Vec::new();
    }
    let mut cells = vec![clean.clone()];
    if let Ok(nb) = geohash::neighbors(&clean) {
        for cell in [nb.n, nb.ne, nb.e, nb.se, nb.s, nb.sw, nb.w, nb.nw] {
            if !cell.is_empty() && !cells.contains(&cell) {
                cells.push(cell);
            }
        }
    }
    cells
}

/// Returns true if `item_geohash` falls inside `center_prefix` or any of its 8 neighbors.
///
/// Guards against overly coarse continent-wide (1–2 character) listing geohashes matching
/// fine proximity filters (`~5 km` / `~20 km`): when the listing's geohash is shorter than
/// the search cell, it must have at least `precision.saturating_sub(1).max(3)` characters.
pub fn geohash_matches_with_neighbors(
    item_geohash: Option<&str>,
    center_prefix: &str,
    precision: usize,
) -> bool {
    let Some(gh) = item_geohash.map(|s| s.trim().to_ascii_lowercase()) else {
        return false;
    };
    if gh.is_empty() {
        return false;
    }
    let eff_precision = precision.clamp(1, 9);
    let cells = geohash_search_cells(center_prefix, eff_precision);
    let min_coarse_len = eff_precision.saturating_sub(1).max(3);
    cells.iter().any(|cell| {
        gh.starts_with(cell) || (gh.len() >= min_coarse_len && cell.starts_with(&gh))
    })
}

/// Returns `true` if `s` is a 64-character ASCII hex string (Nostr event ID or pubkey).
pub fn is_valid_hex_64(s: &str) -> bool {
    let trimmed = s.trim();
    trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Shared coordinate parser `(kind, lowercase_64_hex_pubkey, d_tag)`.
///
/// Preserves exact NIP-01 `d`-tag case and internal colons while rejecting
/// empty `d`-tags, leading `:`, and ASCII control characters (`<= 0x1f`, `0x7f`).
pub fn parse_coord_parts(coord: &str) -> Option<(u16, String, String)> {
    let mut parts = coord.trim().splitn(3, ':');
    let kind: u16 = parts.next()?.parse().ok()?;
    let pubkey = parts.next()?.trim().to_ascii_lowercase();
    let d_tag = parts.next()?;
    if !is_valid_hex_64(&pubkey)
        || d_tag.is_empty()
        || d_tag.starts_with(':')
        || d_tag.bytes().any(|b| b <= 0x1f || b == 0x7f)
    {
        return None;
    }
    Some((kind, pubkey, d_tag.to_string()))
}

/// Parse and validate a `kind 30402` product coordinate (`30402:<64-hex-pubkey>:<d-tag>`),
/// returning `(lowercase_64_hex_merchant_pubkey, exact_case_d_tag)`.
pub fn parse_product_coordinate(coord: &str) -> Option<(String, String)> {
    let (kind, pubkey, d_tag) = parse_coord_parts(coord)?;
    (kind == KIND_PRODUCT).then_some((pubkey, d_tag))
}

/// Canonicalize an addressable coordinate (`<kind>:<lowercase_pubkey>:<d_tag>`).
pub fn normalize_coordinate(coord: &str) -> Option<String> {
    let (kind, pk, d) = parse_coord_parts(coord)?;
    Some(format!("{kind}:{pk}:{d}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_exact_price_formatting() {
        assert_eq!(format_market_price(45000.0, "sats"), "45,000 sats");
        assert_eq!(format_market_price(1.0, "sat"), "1 sat");
        assert_eq!(format_market_price(0.001, "BTC"), "0.001 BTC");
        assert_eq!(format_market_price(0.00000125, "BTC"), "0.00000125 BTC");
        assert_eq!(format_market_price(29.0, "USD"), "$29.00 USD");
        assert_eq!(format_market_price(15.5, "EUR"), "€15.50 EUR");
        assert_eq!(format_market_price(1500.0, "JPY"), "¥1,500 JPY");
        assert_eq!(format_market_price_compact(29.95, "USD"), "$29.95");
    }

    #[test]
    fn test_scruple_and_bch_formatting() {
        assert_eq!(currency_symbol("XSL"), Some("℈"));
        assert_eq!(format_market_price(1.25, "XSL"), "1.25 XSL");
        assert_eq!(format_market_price_compact(1.25, "XSL"), "1.25 XSL");
        assert_eq!(format_market_price(50_000.0, "grains"), "50,000 grains");
        assert_eq!(format_market_price(0.001, "BCH"), "0.001 BCH");
        assert_eq!(format_market_price(50_000.0, "bch-sat"), "50,000 BCH sats");
    }

    #[test]
    fn test_interleave_by_merchant() {
        let items = vec![("A", 1), ("A", 2), ("A", 3), ("B", 1), ("B", 2), ("C", 1)];
        let mixed = interleave_by_merchant(items, 1, |(m, _)| m.to_string());
        assert_eq!(
            mixed,
            vec![("A", 1), ("B", 1), ("C", 1), ("A", 2), ("B", 2), ("A", 3)]
        );
    }

    #[test]
    fn test_geohash_neighbors_matching() {
        assert!(geohash_matches_with_neighbors(Some("9q8yyk8"), "9q8y", 4));
        let cells = geohash_search_cells("9q8y", 4);
        assert!(cells.len() >= 9);
        assert!(geohash_matches_with_neighbors(Some(&cells[1]), "9q8y", 4));
        assert!(!geohash_matches_with_neighbors(Some("u4pruyd"), "9q8y", 4));

        // 3.14b: Precision 6 center supports true precision 5 (~5 km) filtering and blocks
        // coarse 1–2 char continent-wide listing geohashes.
        assert!(geohash_matches_with_neighbors(Some("9q8yyk8"), "9q8yyk", 5));
        assert!(geohash_matches_with_neighbors(Some("9q8y"), "9q8yyk", 5));
        assert!(!geohash_matches_with_neighbors(Some("9q8"), "9q8yyk", 5));
        assert!(!geohash_matches_with_neighbors(Some("9q"), "9q8yyk", 5));
        assert!(!geohash_matches_with_neighbors(Some("9"), "9q8yyk", 5));
        assert!(!geohash_matches_with_neighbors(Some("9q"), "9q8yyk", 4));
        assert!(geohash_matches_with_neighbors(Some("9q8"), "9q8yyk", 4));
        assert!(!geohash_matches_with_neighbors(Some("9q"), "9q8yyk", 3));
    }

    #[test]
    fn test_currency_and_decimal_precision_validation() {
        assert!(is_valid_currency_code("USD"));
        assert!(is_valid_currency_code("sats"));
        assert!(is_valid_currency_code("sat"));
        assert!(is_valid_currency_code("BTC"));
        assert!(is_valid_currency_code("BCH"));
        assert!(is_valid_currency_code("bch-sat"));
        assert!(is_valid_currency_code("XSL"));
        assert!(is_valid_currency_code("grains"));
        assert!(!is_valid_currency_code(""));
        assert!(!is_valid_currency_code("US"));
        assert!(!is_valid_currency_code("USDD"));
        assert!(!is_valid_currency_code("123"));

        // Valid amounts
        assert_eq!(validate_decimal_precision_for_currency("1000", "SATS"), Ok(1000.0));
        assert_eq!(validate_decimal_precision_for_currency("0.00000001", "BTC"), Ok(1e-8));
        assert_eq!(validate_decimal_precision_for_currency("25.50", "USD"), Ok(25.5));
        assert_eq!(validate_decimal_precision_for_currency("1500", "JPY"), Ok(1500.0));

        // Rejected fractional sats, sub-sat BTC, sub-cent fiat, NaN/Inf/neg
        assert!(validate_decimal_precision_for_currency("10.5", "SAT").is_err());
        assert!(validate_decimal_precision_for_currency("10.5", "SATS").is_err());
        assert!(validate_decimal_precision_for_currency("0.000000001", "BTC").is_err());
        assert!(validate_decimal_precision_for_currency("12.345", "USD").is_err());
        assert!(validate_decimal_precision_for_currency("1500.5", "JPY").is_err());
        assert!(validate_decimal_precision_for_currency("-5", "USD").is_err());
        assert!(validate_decimal_precision_for_currency("NaN", "USD").is_err());
        assert!(validate_decimal_precision_for_currency("Infinity", "USD").is_err());
        assert!(validate_amount_for_currency(f64::NAN, "USD").is_err());
        assert!(validate_amount_for_currency(f64::INFINITY, "USD").is_err());
        assert!(validate_amount_for_currency(-1.0, "SATS").is_err());
        assert!(validate_amount_for_currency(1.5, "SATS").is_err());
        assert!(validate_amount_for_currency(1e-9, "BTC").is_err());
        assert_eq!(validate_amount_for_currency(1e-8, "BTC"), Ok(1));

        let pk = "a".repeat(64);
        assert_eq!(
            parse_product_coordinate(&format!("30402:{}:Widget-1", pk.to_uppercase())),
            Some((pk.clone(), "Widget-1".to_string()))
        );
        // P2-36: Mixed-case d-tags stay distinct; internal colons allowed; leading `:` and control chars rejected.
        let c_upper = normalize_coordinate(&format!("30402:{}:WidgetA", pk.to_uppercase())).unwrap();
        let c_lower = normalize_coordinate(&format!("30402:{pk}:widgeta")).unwrap();
        assert_ne!(c_upper, c_lower);
        assert_eq!(
            normalize_coordinate(&format!("30402:{pk}:ns:WidgetA")),
            Some(format!("30402:{pk}:ns:WidgetA"))
        );
        assert!(parse_coord_parts(&format!("30402:{pk}::leading")).is_none());
        assert!(parse_coord_parts(&format!("30402:{pk}:bad\x00null")).is_none());
        assert!(parse_coord_parts(&format!("30402:{pk}:bad\nline")).is_none());
        assert!(parse_coord_parts(&format!("30402:{pk}:bad\x7fdel")).is_none());
        assert!(parse_product_coordinate("30402:nothex:widget").is_none());
        assert!(parse_product_coordinate(&format!("37515:{pk}:place")).is_none());
    }
}
