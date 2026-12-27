//! Unified 29-currency + Scruple (`XSL`) regional payment method directory
//! and currency-aware amount formatter for Mostro P2P flows.
//!
//! Shared across `/mostro/create` (Order Creation Studio), `P2POrderFilters`
//! (Filter Sheet), and `PreTakeReviewModal` (range quick-picks & summaries).

use crate::scruple::SCRUPLE_PAYMENT_METHODS;

/// Full list of currencies in the curated regional payment method directory
/// (alphabetical, plus `XSL` for Scruple).
pub const DIRECTORY_CURRENCIES: &[&str] = &[
    "ARS", "AUD", "BOB", "BRL", "CAD", "CHF", "CLP", "COP", "CRC", "CUP", "EUR", "GBP", "JPY",
    "KES", "MLC", "MWK", "MXN", "MZN", "NGN", "PEN", "PHP", "PYG", "TZS", "UGX", "USD", "VES",
    "XSL", "ZAR", "ZMW",
];

/// Popular currencies surfaced as quick-pick chips in filters and forms.
pub const COMMON_CURRENCIES: &[&str] = &[
    "USD", "EUR", "GBP", "BRL", "MXN", "ARS", "COP", "CAD", "AUD", "XSL",
];

/// Fallback payment methods when a currency is not in the curated directory
/// or when no currency is selected yet.
pub const DEFAULT_PAYMENT_METHODS: &[&str] = &[
    "Bank Transfer",
    "Revolut",
    "Wise",
    "SEPA instant",
    "Zelle",
    "PIX",
    "Cash in person",
];

/// Return curated regional payment methods for `currency` (case-insensitive).
///
/// Covers all 28 standard fiat currencies + Scruple (`XSL`), falling back to
/// generic methods for unlisted ISO codes.
pub fn payment_methods_for_currency(currency: &str) -> &'static [&'static str] {
    match currency.trim().to_ascii_uppercase().as_str() {
        "ARS" => &[
            "Mercado Pago",
            "MODO",
            "CVU",
            "Belo",
            "Lemon",
            "CBU",
            "Efectivo",
        ],
        "AUD" => &["PayID", "Alipay", "Cash deposit", "Revolut", "Cash"],
        "BOB" => &["QR", "Transferencia Bancaria", "Efectivo"],
        "BRL" => &["PIX", "TED", "PicPay", "Depósito", "Cash"],
        "CAD" => &[
            "Interac e-Transfer",
            "Any national bank",
            "Wise",
            "Revolut",
            "Cash",
        ],
        "CHF" => &["TWINT", "Bank Transfer", "Cash"],
        "CLP" => &[
            "MACH",
            "Cuenta RUT",
            "Mercado Pago",
            "Transferencia bancaria",
            "Efectivo",
        ],
        "COP" => &[
            "Nequi",
            "Daviplata",
            "PSE",
            "Llaves BRE-B",
            "Transferencia bancaria",
            "Efectivo",
        ],
        "CRC" => &["Bank transfer (IBAN)", "SINPE Móvil", "Cash"],
        "CUP" => &[
            "Transfermovil",
            "EnZona",
            "Tarjeta Clásica",
            "Saldo móvil",
            "MiTransfer",
            "Efectivo",
        ],
        "EUR" => &[
            "SEPA instant",
            "Revolut",
            "Wise",
            "Bizum",
            "Bank Transfer",
            "Satispay",
            "HalCash",
            "Payoneer",
            "BBVA Efectivo Móvil",
            "QR Santander",
            "Cash",
        ],
        "GBP" => &[
            "Bank Transfer",
            "Revolut",
            "Monzo",
            "Wise",
            "Any national bank",
            "Cash",
        ],
        "JPY" => &["PayPay", "Bank Transfer", "Cash"],
        "KES" => &[
            "M-PESA",
            "Equity Bank",
            "NCBA Bank",
            "Airtel Money",
            "Co-operative Bank",
            "Standard Chartered",
            "Ecobank",
            "GTBank",
            "Pochi la Biashara",
            "Cash",
        ],
        "MLC" => &["Transfermovil", "EnZona"],
        "MWK" => &["Airtel Money", "TNM Mpamba", "Bank Transfer", "Cash"],
        "MXN" => &["SPEI", "CoDi", "Retiro Cajero BBVA", "Efectivo"],
        "MZN" => &["M-Pesa", "e-Mola", "Millennium bim", "BCI", "Cash"],
        "NGN" => &[
            "OPay",
            "PalmPay",
            "Moniepoint",
            "GTBank",
            "Access Bank",
            "UBA",
            "Zenith Bank",
            "Bank Transfer",
            "Cash",
        ],
        "PEN" => &["Yape", "Plin", "QR Yape", "Transferencia bancaria", "Cash"],
        "PHP" => &["GCash", "Any national bank", "Cash"],
        "PYG" => &["SIPAP", "Transferencia bancaria", "Efectivo"],
        "TZS" => &[
            "M-Pesa",
            "Mixx by Yas (Tigo Pesa)",
            "Airtel Money",
            "Halopesa",
            "CRDB Bank",
            "Cash",
        ],
        "UGX" => &["MTN MoMo", "Airtel Money", "Chipper Cash", "Cash"],
        "USD" => &[
            "Zelle",
            "Strike",
            "Wise",
            "Revolut",
            "Cash App",
            "Venmo",
            "PayPal",
            "Payoneer",
            "N1CO",
            "Transfer365",
            "Cash",
        ],
        "VES" => &[
            "Pago Móvil",
            "Binance P2P",
            "Transferencia bancaria",
            "Efectivo",
        ],
        "XSL" => SCRUPLE_PAYMENT_METHODS,
        "ZAR" => &[
            "Capitec",
            "FNB",
            "Absa",
            "Nedbank",
            "Standard Bank",
            "FNB eWallet",
            "MTN MoMo",
            "Cash",
        ],
        "ZMW" => &[
            "Airtel Money",
            "MTN MoMo",
            "Zamtel Kwacha",
            "FNB eWallet",
            "Stanbic Bank",
            "SPENN",
            "Cash",
        ],
        _ => DEFAULT_PAYMENT_METHODS,
    }
}

/// Whether `currency` is conventionally displayed without fractional decimals.
pub fn is_zero_decimal_currency(currency: &str) -> bool {
    matches!(
        currency.trim().to_ascii_uppercase().as_str(),
        "JPY" | "ARS" | "COP" | "CLP" | "PYG" | "UGX" | "TZS" | "KES" | "MWK" | "XSL"
    )
}

fn format_with_commas(n: u64) -> String {
    let s = n.to_string();
    let len = s.len();
    if len <= 3 {
        return s;
    }
    let mut out = String::with_capacity(len + (len - 1) / 3);
    for (idx, ch) in s.chars().enumerate() {
        if idx > 0 && (len - idx).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Format a numeric fiat/XSL amount according to the currency's decimal conventions
/// (0 decimals for `JPY`, `ARS`, `COP`, `CLP`, `PYG`, `UGX`, `TZS`, `KES`, `MWK`, `XSL`;
/// 2 decimals for `USD`, `EUR`, `BRL`, etc. unless integer quick-pick rounding is requested).
pub fn format_fiat_number(amount: f64, currency: &str) -> String {
    if !amount.is_finite() {
        return "0".to_string();
    }
    let sign = if amount < 0.0 { "-" } else { "" };
    let abs = amount.abs();
    if is_zero_decimal_currency(currency) {
        let rounded = abs.round() as u64;
        format!("{sign}{}", format_with_commas(rounded))
    } else {
        let cents = (abs * 100.0).round() as u64;
        let whole = cents / 100;
        let frac = cents % 100;
        format!("{sign}{}.{frac:02}", format_with_commas(whole))
    }
}

/// Format a fiat/XSL amount together with its uppercase currency code (e.g.
/// `"100.00 USD"`, `"15,000 JPY"`, `"50 XSL"`).
pub fn format_fiat_amount(amount: f64, currency: &str) -> String {
    let code = currency.trim().to_ascii_uppercase();
    let num = format_fiat_number(amount, &code);
    if code.is_empty() {
        num
    } else {
        format!("{num} {code}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_directory_currency_resolves_non_default_methods_case_insensitively() {
        assert_eq!(DIRECTORY_CURRENCIES.len(), 29);
        for cur in DIRECTORY_CURRENCIES {
            let upper = payment_methods_for_currency(cur);
            let lower = payment_methods_for_currency(&cur.to_ascii_lowercase());
            assert_eq!(upper, lower, "case-insensitive lookup failed for {cur}");
            assert!(!upper.is_empty(), "{cur} must have at least one method");
            assert_ne!(
                upper,
                DEFAULT_PAYMENT_METHODS,
                "{cur} unexpectedly fell back to default"
            );
        }
        assert_eq!(payment_methods_for_currency("ZZZ"), DEFAULT_PAYMENT_METHODS);
        assert!(payment_methods_for_currency("CRC").contains(&"SINPE Móvil"));
        assert!(payment_methods_for_currency("PHP").contains(&"GCash"));
        assert!(payment_methods_for_currency("XSL").contains(&"Scruple L1 (On-Chain)"));
    }

    #[test]
    fn format_fiat_amount_respects_zero_and_two_decimal_currencies() {
        assert_eq!(format_fiat_amount(100.0, "USD"), "100.00 USD");
        assert_eq!(format_fiat_amount(1234.5, "eur"), "1,234.50 EUR");
        assert_eq!(format_fiat_amount(15000.0, "JPY"), "15,000 JPY");
        assert_eq!(format_fiat_amount(50000.0, "ARS"), "50,000 ARS");
        assert_eq!(format_fiat_amount(250000.0, "COP"), "250,000 COP");
        assert_eq!(format_fiat_amount(99000.0, "CLP"), "99,000 CLP");
        assert_eq!(format_fiat_amount(50.0, "XSL"), "50 XSL");
    }
}
