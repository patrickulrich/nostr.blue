//! Bitcoin Price Service
//!
//! Fetches BTC prices from CoinGecko API for fiat currency conversions.
//! CoinGecko supports CORS and provides free API access.
//!
//! C1: also ingests Mostro daemon rates from kind 30078 events
//! (`d = "mostro-rates"`, content = Yadio-format JSON
//! `{"BTC": {"USD": ...}}`). Per Mobile's `nostr_exchange_service.dart`
//! cascade pattern, Mostro rates take precedence when fresh — they
//! represent the daemon's actual quote (more relevant for trades on
//! that daemon than broad-market CoinGecko).
#![cfg_attr(not(any(feature = "mostro", feature = "marketplace", feature = "cashu", feature = "bch")), allow(dead_code))]
use crate::platform::http::http_client;
use dioxus::prelude::*;
use dioxus_stores::GlobalStore;
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Debug, Default, PartialEq, Store)]
pub struct RateTable {
    pub data: HashMap<String, f64>,
}

/// CoinGecko simple price response
/// Returns: { "bitcoin": { "usd": ... }, "bitcoin-cash": { "usd": ... } }
#[derive(Debug, Clone, Deserialize)]
pub struct CoinGeckoResponse {
    #[serde(default)]
    pub bitcoin: HashMap<String, f64>,
    #[serde(default, rename = "bitcoin-cash")]
    pub bitcoin_cash: HashMap<String, f64>,
}
/// Cached BTC prices by currency (USD, EUR, GBP, etc.)
pub static BTC_PRICES: GlobalStore<RateTable> = Global::new(RateTable::default);
/// Cached BCH prices by currency (USD, EUR, GBP, etc.) — fetched in the same CoinGecko call.
pub static BCH_PRICES: GlobalStore<RateTable> = Global::new(RateTable::default);
/// Last fetch timestamp (unix seconds) for the CoinGecko/HTTP source.
pub static PRICE_LAST_FETCH: GlobalSignal<u64> = Signal::global(|| 0);

/// C1: Mostro-rates freshness. Timestamp of the last successful
/// `ingest_mostro_rates` call. 0 means no Mostro rates have been ingested.
pub static MOSTRO_RATES_FETCHED_AT: GlobalSignal<u64> = Signal::global(|| 0);

/// Monotonic `created_at` of the newest authenticated kind-30078 `mostro-rates` event.
pub static MOSTRO_RATES_EVENT_CREATED_AT: GlobalSignal<u64> = Signal::global(|| 0);

/// C1: currencies most recently ingested from the Mostro daemon's kind
/// 30078 event. Lets `get_btc_price` prefer the daemon's quote over
/// broad-market rates.
pub static MOSTRO_RATES: GlobalStore<RateTable> = Global::new(RateTable::default);

/// 15-minute freshness window for Mostro rates (daemon publishes every ~5m).
const MOSTRO_RATES_FRESH_SECS: u64 = 15 * 60;

/// Maximum acceptable event age for an incoming kind-30078 `mostro-rates` event.
const MOSTRO_RATES_MAX_EVENT_AGE_SECS: u64 = 3600;

/// Supported fiat display currency metadata shared by FX price fetching and
/// Settings currency dropdowns so they can never drift.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FiatCurrencyOption {
    pub code: &'static str,
    pub symbol: &'static str,
    pub label: &'static str,
}

/// Canonical list of supported fiat display currencies.
pub const SUPPORTED_FIAT_CURRENCIES: &[FiatCurrencyOption] = &[
    FiatCurrencyOption { code: "USD", symbol: "$", label: "USD ($)" },
    FiatCurrencyOption { code: "EUR", symbol: "€", label: "EUR (€)" },
    FiatCurrencyOption { code: "GBP", symbol: "£", label: "GBP (£)" },
    FiatCurrencyOption { code: "CAD", symbol: "CA$", label: "CAD (CA$)" },
    FiatCurrencyOption { code: "AUD", symbol: "A$", label: "AUD (A$)" },
    FiatCurrencyOption { code: "CHF", symbol: "CHF", label: "CHF" },
    FiatCurrencyOption { code: "JPY", symbol: "¥", label: "JPY (¥)" },
    FiatCurrencyOption { code: "BRL", symbol: "R$", label: "BRL (R$)" },
    FiatCurrencyOption { code: "MXN", symbol: "MX$", label: "MXN (MX$)" },
    FiatCurrencyOption { code: "TRY", symbol: "₺", label: "TRY (₺)" },
    FiatCurrencyOption { code: "ARS", symbol: "ARS$", label: "ARS (ARS$)" },
    FiatCurrencyOption { code: "COP", symbol: "COP$", label: "COP (COP$)" },
];

/// Comma-separated lowercase currency list for CoinGecko's `vs_currencies=` query parameter.
pub fn supported_currencies_query_param() -> String {
    SUPPORTED_FIAT_CURRENCIES
        .iter()
        .map(|c| c.code.to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join(",")
}

static PRICE_FETCH_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Deserialize)]
struct CoinbaseRatesEnvelope {
    data: CoinbaseRatesData,
}

#[derive(Debug, Clone, Deserialize)]
struct CoinbaseRatesData {
    rates: HashMap<String, String>,
}

/// Fallback BCH fiat rate fetch via Coinbase public spot rates API if CoinGecko rate-limits (429).
async fn fetch_bch_prices_coinbase_fallback() -> Result<(), String> {
    let url = "https://api.coinbase.com/v2/exchange-rates?currency=BCH";
    let response = http_client()
        .map_err(|e| format!("HTTP client init failed: {}", e))?
        .get(url)
        .send()
        .await
        .map_err(|e| format!("Coinbase BCH fallback fetch failed: {}", e))?;
    if !response.status().is_success() {
        return Err(format!("Coinbase BCH API error: {}", response.status()));
    }
    let env: CoinbaseRatesEnvelope = response
        .json()
        .await
        .map_err(|e| format!("Coinbase BCH parse error: {}", e))?;
    let mut updated = 0usize;
    {
        let mut bch_store = BCH_PRICES.resolve().data();
        let mut bch_prices = bch_store.write();
        for opt in SUPPORTED_FIAT_CURRENCIES {
            let upper = opt.code.to_string();
            if let Some(raw) = env.data.rates.get(&upper)
                && let Ok(val) = raw.parse::<f64>()
                && val > 0.0
                && val.is_finite()
            {
                bch_prices.insert(upper, val);
                updated += 1;
            }
        }
    }
    if updated == 0 {
        return Err("Coinbase BCH fallback returned no usable currencies".to_string());
    }
    log::debug!("Updated {updated} BCH prices via Coinbase fallback");
    Ok(())
}

/// Fallback: fetch BTC spot rates from Coinbase when CoinGecko fails/rate-limits so
/// `BTC_PRICES` is never starved during a BCH-only fallback.
async fn fetch_btc_prices_coinbase_fallback() -> Result<(), String> {
    let url = "https://api.coinbase.com/v2/exchange-rates?currency=BTC";
    let response = http_client()
        .map_err(|e| format!("HTTP client init failed: {}", e))?
        .get(url)
        .send()
        .await
        .map_err(|e| format!("Coinbase BTC fallback failed: {}", e))?;
    if !response.status().is_success() {
        return Err(format!("Coinbase BTC API error: {}", response.status()));
    }
    let env: CoinbaseRatesEnvelope = response
        .json()
        .await
        .map_err(|e| format!("Coinbase BTC parse error: {}", e))?;
    let mut updated = 0usize;
    {
        let mut btc_store = BTC_PRICES.resolve().data();
        let mut btc_prices = btc_store.write();
        for opt in SUPPORTED_FIAT_CURRENCIES {
            let upper = opt.code.to_string();
            if let Some(raw) = env.data.rates.get(&upper)
                && let Ok(val) = raw.parse::<f64>()
                && val > 0.0
                && val.is_finite()
            {
                btc_prices.insert(upper, val);
                updated += 1;
            }
        }
    }
    if updated == 0 {
        return Err("Coinbase BTC fallback returned no usable currencies".to_string());
    }
    log::debug!("Updated {updated} BTC prices via Coinbase fallback");
    Ok(())
}

/// Fetch BTC and BCH prices from CoinGecko in a single CORS-friendly request,
/// falling back to Coinbase spot rates for BCH if CoinGecko rate-limits or errors.
pub async fn fetch_btc_prices() -> Result<(), String> {
    let url = format!(
        "https://api.coingecko.com/api/v3/simple/price?ids=bitcoin,bitcoin-cash&vs_currencies={}",
        supported_currencies_query_param(),
    );
    let cg_result: Result<CoinGeckoResponse, String> = async {
        let response = http_client()
            .map_err(|e| format!("HTTP client init failed: {}", e))?
            .get(&url)
            .send()
            .await
            .map_err(|e| format!("Failed to fetch prices: {}", e))?;
        if !response.status().is_success() {
            return Err(format!("CoinGecko API error: {}", response.status()));
        }
        response
            .json()
            .await
            .map_err(|e| format!("Failed to parse prices: {}", e))
    }
    .await;

    match cg_result {
        Ok(data) => {
            {
                let mut data_store = BTC_PRICES.resolve().data();
                let mut prices = data_store.write();
                for (currency, price) in data.bitcoin {
                    prices.insert(currency.to_uppercase(), price);
                }
            }
            if !data.bitcoin_cash.is_empty() {
                let mut bch_store = BCH_PRICES.resolve().data();
                let mut bch_prices = bch_store.write();
                for (currency, price) in data.bitcoin_cash {
                    bch_prices.insert(currency.to_uppercase(), price);
                }
            } else {
                let _ = fetch_bch_prices_coinbase_fallback().await;
            }
            *PRICE_LAST_FETCH.write() = crate::platform::timestamp::now_secs();
            log::debug!("Updated BTC + BCH prices from CoinGecko");
            Ok(())
        }
        Err(cg_err) => {
            let btc_ok = fetch_btc_prices_coinbase_fallback().await.is_ok();
            let bch_ok = fetch_bch_prices_coinbase_fallback().await.is_ok();
            if btc_ok {
                *PRICE_LAST_FETCH.write() = crate::platform::timestamp::now_secs();
                log::debug!(
                    "CoinGecko unavailable ({cg_err}); hydrated prices via Coinbase fallback (btc={btc_ok}, bch={bch_ok})"
                );
                Ok(())
            } else if bch_ok {
                // BCH hydrated, but BTC is still stale/empty — do NOT mark PRICE_LAST_FETCH fresh
                // so the next tick retries BTC price hydration.
                log::debug!(
                    "CoinGecko unavailable ({cg_err}); hydrated BCH only via Coinbase fallback (BTC still stale)"
                );
                Ok(())
            } else {
                Err(cg_err)
            }
        }
    }
}

/// C1: ingest Mostro rates from a kind 30078 event's content. The
/// expected format matches Yadio: `{"BTC": {"USD": 50000.0, "EUR": ...}}`.
/// Replaces the previous Mostro-rates map entirely (matches Mobile's
/// `_cachedRates = rates` semantics — first successful source wins, no
/// merge). On parse error, leaves the existing map untouched so a single
/// malformed event doesn't wipe good data.
pub fn ingest_mostro_rates(content: &str) -> Result<usize, String> {
    let rates = parse_mostro_rates(content)?;
    let count = rates.len();
    *MOSTRO_RATES.resolve().data().write() = rates;
    *MOSTRO_RATES_FETCHED_AT.write() = crate::platform::timestamp::now_secs();
    log::debug!("Ingested {count} Mostro rates from kind 30078 event");
    Ok(count)
}

/// C1: pure parser for Mostro rates content. Extracted so tests can
/// exercise the parsing without a Dioxus runtime (the GlobalSignal
/// mutation in `ingest_mostro_rates` requires a runtime).
fn parse_mostro_rates(content: &str) -> Result<HashMap<String, f64>, String> {
    let parsed: HashMap<String, HashMap<String, f64>> = serde_json::from_str(content)
        .map_err(|e| format!("Mostro rates parse error: {e}"))?;
    let btc_rates = parsed
        .get("BTC")
        .ok_or_else(|| "Missing 'BTC' key in Mostro rates".to_string())?;
    let mut rates = HashMap::new();
    for (currency, price) in btc_rates {
        // Skip BTC→BTC (= 1) — matches Mobile's behavior.
        if currency.eq_ignore_ascii_case("BTC") {
            continue;
        }
        if *price > 0.0 && price.is_finite() {
            rates.insert(currency.to_uppercase(), *price);
        }
    }
    if rates.is_empty() {
        return Err("No usable rates in Mostro rates event".to_string());
    }
    Ok(rates)
}

/// C1: true if Mostro rates were ingested within the last 5 minutes.
pub fn mostro_rates_are_fresh() -> bool {
    let fetched_at = *MOSTRO_RATES_FETCHED_AT.read();
    if fetched_at == 0 {
        return false;
    }
    let now = crate::platform::timestamp::now_secs();
    now.saturating_sub(fetched_at) <= MOSTRO_RATES_FRESH_SECS
}

/// Clear cached daemon exchange rates (called on daemon switch and logout).
#[cfg_attr(not(feature = "mostro"), allow(dead_code))]
pub fn clear_mostro_rates() {
    if dioxus::core::Runtime::try_current().is_some() {
        MOSTRO_RATES.resolve().data().write().clear();
        *MOSTRO_RATES_FETCHED_AT.write() = 0;
        *MOSTRO_RATES_EVENT_CREATED_AT.write() = 0;
    }
}

/// Authenticate and ingest a kind-30078 `mostro-rates` event from the active daemon.
///
/// Enforces:
/// 1. `event.pubkey == expected_daemon`
/// 2. Valid Nostr signature (`event.verify()`)
/// 3. Monotonic `event.created_at >= MOSTRO_RATES_EVENT_CREATED_AT`
/// 4. Event age ≤ 1 hour (`now - created_at <= 3600`)
#[cfg_attr(not(feature = "mostro"), allow(dead_code))]
pub fn ingest_mostro_rates_event(
    event: &nostr::event::Event,
    expected_daemon: &nostr::key::PublicKey,
) -> Result<usize, String> {
    if event.pubkey != *expected_daemon {
        return Err("Ignoring mostro-rates event from non-active daemon".to_string());
    }
    if event.verify().is_err() {
        return Err("Ignoring mostro-rates event with invalid signature".to_string());
    }
    let event_ts = event.created_at.as_secs();
    let now = crate::platform::timestamp::now_secs();
    if now.saturating_sub(event_ts) > MOSTRO_RATES_MAX_EVENT_AGE_SECS {
        return Err("Ignoring stale mostro-rates event (>1h old)".to_string());
    }
    let last_ts = *MOSTRO_RATES_EVENT_CREATED_AT.read();
    if event_ts < last_ts {
        return Err("Ignoring older mostro-rates event".to_string());
    }
    let count = ingest_mostro_rates(&event.content)?;
    *MOSTRO_RATES_EVENT_CREATED_AT.write() = event_ts;
    Ok(count)
}

/// Pure multi-source BTC price lookup cascade (testable without Dioxus runtime).
///
/// Order: fresh `mostro_rates` → `yadio_rates` → `btc_prices` → `None`.
/// NEVER silently substitutes `"USD"` for an unknown currency (which would be
/// off by 50×–10,000× for VES, CUP, BOB, PYG, CLP, PEN, etc.).
pub(crate) fn resolve_btc_price_cascade(
    currency: &str,
    mostro_rates: Option<&HashMap<String, f64>>,
    yadio_rates: &HashMap<String, f64>,
    btc_prices: &HashMap<String, f64>,
) -> Option<f64> {
    let upper = currency.trim().to_uppercase();
    if upper.is_empty() {
        return None;
    }
    if let Some(m) = mostro_rates
        && let Some(p) = m.get(&upper).copied()
        && p > 0.0
        && p.is_finite()
    {
        return Some(p);
    }
    if let Some(p) = yadio_rates.get(&upper).copied()
        && p > 0.0
        && p.is_finite()
    {
        return Some(p);
    }
    if let Some(p) = btc_prices.get(&upper).copied()
        && p > 0.0
        && p.is_finite()
    {
        return Some(p);
    }
    None
}

/// Get cached BTC price for `currency` via the strict cascade:
/// fresh `MOSTRO_RATES` → `YADIO_RATES` → `BTC_PRICES` → `None`.
pub fn get_btc_price(currency: &str) -> Option<f64> {
    let mostro_map = if mostro_rates_are_fresh() {
        Some(MOSTRO_RATES.resolve().data().read().clone())
    } else {
        None
    };
    #[cfg(feature = "mostro")]
    let yadio_map = crate::services::payments::yadio::YADIO_RATES
        .resolve()
        .data()
        .read()
        .clone();
    #[cfg(not(feature = "mostro"))]
    let yadio_map: HashMap<String, f64> = HashMap::new();
    let cg_store = BTC_PRICES.resolve().data();
    let cg_map = cg_store.read();
    resolve_btc_price_cascade(currency, mostro_map.as_ref(), &yadio_map, &cg_map)
}
/// Convert fiat amount to satoshis using cached BTC price
/// Returns None if no price is available, amount is invalid, or result would overflow
///
/// # Arguments
/// * `amount` - The fiat amount to convert (must be non-negative and finite)
/// * `currency` - The fiat currency code (e.g., "USD", "EUR")
///
/// # Examples
/// ```ignore
/// // If BTC = $100,000 USD
/// let sats = fiat_to_sats(100.0, "USD");
/// // Returns Some(100_000) (100 USD = 0.001 BTC = 100,000 sats)
/// ```
pub fn fiat_to_sats(amount: f64, currency: &str) -> Option<u64> {
    if amount < 0.0 || !amount.is_finite() {
        return None;
    }
    let btc_price = get_btc_price(currency)?;
    if btc_price <= 0.0 || !btc_price.is_finite() {
        return None;
    }
    let sats = (amount / btc_price) * 100_000_000.0;
    if sats < 0.0 || !sats.is_finite() || sats > u64::MAX as f64 {
        return None;
    }
    Some(sats as u64)
}
/// Convert satoshis to fiat amount using cached BTC price.
pub fn sats_to_fiat(sats: u64, currency: &str) -> Option<f64> {
    let btc_price = get_btc_price(currency)?;
    if btc_price <= 0.0 || !btc_price.is_finite() {
        return None;
    }
    let val = (sats as f64 / 100_000_000.0) * btc_price;
    val.is_finite().then_some(val)
}

/// Get cached BCH price for `currency` (from CoinGecko `bitcoin-cash`).
pub fn get_bch_price(currency: &str) -> Option<f64> {
    dioxus::core::Runtime::try_current()?;
    let upper = currency.trim().to_uppercase();
    if upper.is_empty() {
        return None;
    }
    let store = BCH_PRICES.resolve().data();
    let map = store.read();
    map.get(&upper)
        .copied()
        .filter(|&p| p > 0.0 && p.is_finite())
}

/// Convert a fiat amount into Bitcoin Cash satoshis using cached BCH price.
pub fn fiat_to_bch_sats(amount: f64, currency: &str) -> Option<u64> {
    if amount < 0.0 || !amount.is_finite() {
        return None;
    }
    let bch_price = get_bch_price(currency)?;
    let sats = (amount / bch_price) * 100_000_000.0;
    if sats < 0.0 || !sats.is_finite() || sats > u64::MAX as f64 {
        return None;
    }
    Some(sats.round() as u64)
}

/// Convert Bitcoin Cash satoshis into fiat amount using cached BCH price.
pub fn bch_sats_to_fiat(sats: u64, currency: &str) -> Option<f64> {
    let bch_price = get_bch_price(currency)?;
    let val = (sats as f64 / 100_000_000.0) * bch_price;
    val.is_finite().then_some(val)
}

/// Format a secondary conversion string for a listing-native price:
/// - If native is `sats`/`sat`/`btc` -> converts to `display_currency` (default `"USD"`).
/// - If native is fiat -> converts to exact sats (`≈ 41,200 sats`).
pub fn format_secondary_price(
    amount: f64,
    native_currency: &str,
    display_currency: &str,
) -> Option<String> {
    if !amount.is_finite() || amount <= 0.0 {
        return None;
    }
    let native = native_currency.trim().to_ascii_uppercase();
    let preferred = if display_currency.trim().is_empty()
        || display_currency.eq_ignore_ascii_case("SATS")
    {
        "USD"
    } else {
        display_currency.trim()
    };

    if native == "SATS" || native == "SAT" {
        let fiat = sats_to_fiat(amount.round() as u64, preferred)?;
        return Some(format!(
            "≈ {}",
            nostrblue_protocol::nip99_commerce::format_market_price_compact(fiat, preferred)
        ));
    }
    if native == "BTC" {
        let sats = (amount * 100_000_000.0).round() as u64;
        let fiat = sats_to_fiat(sats, preferred)?;
        return Some(format!(
            "≈ {}",
            nostrblue_protocol::nip99_commerce::format_market_price_compact(fiat, preferred)
        ));
    }
    if native == "BCH" {
        let sats = (amount * 100_000_000.0).round() as u64;
        let fiat = bch_sats_to_fiat(sats, preferred)?;
        return Some(format!(
            "≈ {}",
            nostrblue_protocol::nip99_commerce::format_market_price_compact(fiat, preferred)
        ));
    }
    if native == "BCH-SAT" || native == "BCH_SAT" {
        let fiat = bch_sats_to_fiat(amount.round() as u64, preferred)?;
        return Some(format!(
            "≈ {}",
            nostrblue_protocol::nip99_commerce::format_market_price_compact(fiat, preferred)
        ));
    }
    let sats = fiat_to_sats(amount, &native)?;
    Some(format!(
        "≈ {}",
        nostrblue_protocol::nip99_commerce::format_sats_exact(sats)
    ))
}

/// Fetch BTC + BCH prices only if stale, deduplicated across concurrent callers.
pub async fn ensure_prices_fresh() {
    if !prices_are_stale() {
        return;
    }
    if PRICE_FETCH_IN_FLIGHT.swap(true, Ordering::SeqCst) {
        return;
    }
    struct InFlightGuard;
    impl Drop for InFlightGuard {
        fn drop(&mut self) {
            PRICE_FETCH_IN_FLIGHT.store(false, Ordering::SeqCst);
        }
    }
    let _guard = InFlightGuard;
    if let Err(e) = fetch_btc_prices().await {
        log::debug!("FX rate refresh skipped/failed: {e}");
    }
}

/// Check if CoinGecko/HTTP prices are stale (older than 5 minutes).
///
/// Note: this only reflects the HTTP source. Mostro rates have their own
/// freshness check via `mostro_rates_are_fresh`.
pub fn prices_are_stale() -> bool {
    let last_fetch = *PRICE_LAST_FETCH.read();
    if last_fetch == 0 {
        return true;
    }
    let now = crate::platform::timestamp::now_secs();
    now.saturating_sub(last_fetch) > 300
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ingest_mostro_rates_parses_yadio_format() {
        let content = r#"{"BTC": {"USD": 50000.0, "EUR": 45000.5, "ARS": 50000000.0}}"#;
        let rates = parse_mostro_rates(content).unwrap();
        assert_eq!(rates.len(), 3);
        assert_eq!(rates.get("USD"), Some(&50000.0));
        assert_eq!(rates.get("EUR"), Some(&45000.5));
    }

    #[test]
    fn ingest_mostro_rates_skips_btc_to_btc() {
        let content = r#"{"BTC": {"BTC": 1.0, "USD": 50000.0}}"#;
        let rates = parse_mostro_rates(content).unwrap();
        assert_eq!(rates.len(), 1, "BTC→BTC should be skipped");
        assert!(rates.contains_key("USD"));
    }

    #[test]
    fn ingest_mostro_rates_rejects_missing_btc_key() {
        let content = r#"{"USD": 50000.0}"#;
        assert!(parse_mostro_rates(content).is_err());
    }

    #[test]
    fn ingest_mostro_rates_rejects_malformed_json() {
        let content = "not json";
        assert!(parse_mostro_rates(content).is_err());
    }

    #[test]
    fn ingest_mostro_rates_rejects_empty_rate_set() {
        // All-zero rates are dropped as invalid.
        let content = r#"{"BTC": {"USD": 0.0, "EUR": -1.0}}"#;
        assert!(parse_mostro_rates(content).is_err());
    }

    #[test]
    fn ingest_mostro_rates_uppercases_currency_codes() {
        let content = r#"{"BTC": {"usd": 50000.0, "eur": 45000.0}}"#;
        let rates = parse_mostro_rates(content).unwrap();
        assert!(rates.contains_key("USD"));
        assert!(rates.contains_key("EUR"));
        assert!(!rates.contains_key("usd"));
    }

    #[test]
    fn resolve_btc_price_cascade_prioritizes_sources_and_never_falls_back_to_usd() {
        let mut mostro = HashMap::new();
        mostro.insert("USD".to_string(), 91_000.0);
        mostro.insert("VES".to_string(), 5_500_000.0);
        mostro.insert("ZERO".to_string(), 0.0);

        let mut yadio = HashMap::new();
        yadio.insert("USD".to_string(), 90_000.0);
        yadio.insert("CUP".to_string(), 30_000_000.0);

        let mut cg = HashMap::new();
        cg.insert("USD".to_string(), 89_000.0);
        cg.insert("EUR".to_string(), 82_000.0);

        // Fresh Mostro wins over Yadio and CoinGecko.
        assert_eq!(
            resolve_btc_price_cascade("usd", Some(&mostro), &yadio, &cg),
            Some(91_000.0)
        );
        // Without fresh Mostro, Yadio wins over CoinGecko.
        assert_eq!(
            resolve_btc_price_cascade("USD", None, &yadio, &cg),
            Some(90_000.0)
        );
        // Currency only in Yadio resolves cleanly.
        assert_eq!(
            resolve_btc_price_cascade("CUP", Some(&mostro), &yadio, &cg),
            Some(30_000_000.0)
        );
        // Currency only in CoinGecko resolves cleanly.
        assert_eq!(
            resolve_btc_price_cascade("EUR", Some(&mostro), &yadio, &cg),
            Some(82_000.0)
        );
        // Unknown / non-positive currencies MUST return None (never silently USD!).
        assert_eq!(
            resolve_btc_price_cascade("BOB", Some(&mostro), &yadio, &cg),
            None
        );
        assert_eq!(
            resolve_btc_price_cascade("ZERO", Some(&mostro), &yadio, &cg),
            None
        );
    }

    #[test]
    fn supported_fiat_currencies_contains_all_twelve_and_drives_query_param() {
        let codes: Vec<&str> = SUPPORTED_FIAT_CURRENCIES.iter().map(|c| c.code).collect();
        for expected in ["USD", "EUR", "GBP", "CAD", "AUD", "CHF", "JPY", "BRL", "MXN", "TRY", "ARS", "COP"] {
            assert!(codes.contains(&expected), "missing currency {expected}");
        }
        let unique: std::collections::HashSet<&str> = codes.iter().copied().collect();
        assert_eq!(unique.len(), codes.len(), "duplicate currency codes");

        let query = supported_currencies_query_param();
        for code in &codes {
            assert!(
                query.split(',').any(|part| part == code.to_ascii_lowercase()),
                "query missing {code}: {query}"
            );
        }
    }
}
