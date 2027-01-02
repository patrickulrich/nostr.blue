//! Lossless `u128` base-unit decimal formatting for non-BTC Spark tokens.
//!
//! Token rows in `PaymentDetails::Token` carry arbitrary `u128` base units and
//! token-specific decimals (e.g. 6 for USDB/USDC, 8, 18). They MUST NEVER be
//! cast to `u64` satoshis or formatted via floating-point fiat math.

/// Format a raw `u128` base-unit token quantity using exact decimal string
/// scaling with zero overflow and trailing fractional zeros trimmed.
pub fn format_token_amount(raw: u128, decimals: u32) -> String {
    if decimals == 0 {
        return format_with_thousands_separators(&raw.to_string());
    }
    let digits = raw.to_string();
    let dec = decimals as usize;
    let (whole, frac) = if digits.len() <= dec {
        let mut padded = String::with_capacity(dec);
        for _ in 0..(dec - digits.len()) {
            padded.push('0');
        }
        padded.push_str(&digits);
        ("0".to_string(), padded)
    } else {
        let split = digits.len() - dec;
        (digits[..split].to_string(), digits[split..].to_string())
    };
    let trimmed_frac = frac.trim_end_matches('0');
    let whole_fmt = format_with_thousands_separators(&whole);
    if trimmed_frac.is_empty() {
        whole_fmt
    } else {
        format!("{whole_fmt}.{trimmed_frac}")
    }
}

/// Format a raw `u128` token quantity paired with its ticker symbol.
pub fn format_token_with_ticker(raw: u128, decimals: u32, ticker: &str) -> String {
    let amount = format_token_amount(raw, decimals);
    let ticker = ticker.trim();
    if ticker.is_empty() {
        amount
    } else {
        format!("{amount} {ticker}")
    }
}

fn format_with_thousands_separators(digits: &str) -> String {
    if digits.len() <= 3 {
        return digits.to_string();
    }
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    let rem = digits.len() % 3;
    if rem > 0 {
        out.push_str(&digits[..rem]);
        if digits.len() > rem {
            out.push(',');
        }
    }
    let rest = &digits[rem..];
    for (idx, chunk) in rest.as_bytes().chunks(3).enumerate() {
        if idx > 0 {
            out.push(',');
        }
        if let Ok(s) = std::str::from_utf8(chunk) {
            out.push_str(s);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_token_amounts_losslessly_across_extremes() {
        assert_eq!(format_token_amount(0, 6), "0");
        assert_eq!(format_token_amount(0, 0), "0");
        assert_eq!(format_token_amount(1_000_000, 6), "1");
        assert_eq!(format_token_amount(1_500_000, 6), "1.5");
        assert_eq!(format_token_amount(5, 6), "0.000005");
        assert_eq!(format_token_amount(12_345_678_901_234, 6), "12,345,678.901234");
        assert_eq!(
            format_token_with_ticker(2_500_000, 6, "USDB"),
            "2.5 USDB"
        );
        // u128::MAX with 18 decimals never overflows or loses precision
        let max_fmt = format_token_amount(u128::MAX, 18);
        assert_eq!(
            max_fmt,
            "340,282,366,920,938,463,463.374607431768211455"
        );
    }
}
