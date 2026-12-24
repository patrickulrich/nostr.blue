use crate::platform::http::http_client;
use crate::services::payments::btc_price::{RateTable, RateTableStoreExt};
use dioxus::prelude::*;
use dioxus_stores::GlobalStore;
use serde::Deserialize;
use std::collections::HashMap;

#[derive(Debug, Clone, Deserialize)]
struct YadioResponse {
    /// Yadio's `/exrates/BTC` returns uppercase `"BTC"` and occasionally includes
    /// `null` entries for delisted/unsupported currencies (e.g. `"BGN": null`).
    #[serde(rename = "BTC", alias = "btc", default)]
    btc: HashMap<String, Option<f64>>,
}

pub static YADIO_RATES: GlobalStore<RateTable> = Global::new(RateTable::default);
pub static YADIO_LAST_FETCH: GlobalSignal<u64> = Signal::global(|| 0);

pub async fn fetch_yadio_rates() -> Result<(), String> {
    let url = "https://api.yadio.io/exrates/BTC";
    let response = http_client()
        .map_err(|e| format!("HTTP client init failed: {e}"))?
        .get(url)
        .send()
        .await
        .map_err(|e| format!("Yadio fetch failed: {e}"))?;
    if !response.status().is_success() {
        return Err(format!("Yadio API error: {}", response.status()));
    }
    let data: YadioResponse = response
        .json()
        .await
        .map_err(|e| format!("Yadio parse error: {e}"))?;
    let mut store = YADIO_RATES.resolve().data();
    let mut rates = store.write();
    rates.clear();
    for (currency, maybe_rate) in data.btc {
        if let Some(rate) = maybe_rate
            && rate.is_finite()
            && rate > 0.0
        {
            rates.insert(currency.to_uppercase(), rate);
        }
    }
    *YADIO_LAST_FETCH.write() = crate::platform::timestamp::now_secs();
    log::debug!("Updated Yadio rates: {} currencies", rates.len());
    Ok(())
}

pub fn is_currency_supported(code: &str) -> bool {
    let store = YADIO_RATES.resolve().data();
    let rates = store.read();
    rates.contains_key(&code.to_uppercase())
}

pub fn rates_are_stale() -> bool {
    let last = *YADIO_LAST_FETCH.read();
    if last == 0 {
        return true;
    }
    let now = crate::platform::timestamp::now_secs();
    now.saturating_sub(last) > 600
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_real_yadio_uppercase_btc_and_skips_null_entries() {
        let json = r#"{"BTC":{"USD":95123.45,"EUR":88100.2,"BGN":null,"BAD":-1.0,"ZERO":0.0},"timestamp":1700000000}"#;
        let parsed: YadioResponse = serde_json::from_str(json).expect("must deserialize real Yadio JSON");
        let valid: HashMap<String, f64> = parsed
            .btc
            .into_iter()
            .filter_map(|(k, v)| v.filter(|r| r.is_finite() && *r > 0.0).map(|r| (k.to_uppercase(), r)))
            .collect();
        assert_eq!(valid.get("USD").copied(), Some(95123.45));
        assert_eq!(valid.get("EUR").copied(), Some(88100.2));
        assert!(!valid.contains_key("BGN"));
        assert!(!valid.contains_key("BAD"));
        assert!(!valid.contains_key("ZERO"));
    }
}
