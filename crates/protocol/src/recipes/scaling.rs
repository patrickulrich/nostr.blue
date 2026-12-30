//! Pure-Rust recipe ingredient quantity parser, scaler, and vulgar-fraction formatter.
//!
//! Handles integers (`2`), decimals (`1.5`), fractions (`1/2`, `½`), mixed numbers (`1 1/2`, `2½`),
//! ranges (`2-3`), and gracefully leaves uncountable lines (`Salt to taste`) untouched.

/// Parse the numeric base serving count from a `Servings` string like `"4"`, `"4-6 servings"`, or `"Makes 12"`.
pub fn parse_base_servings(raw: &str) -> Option<f64> {
    let mut num_buf = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_digit() || (ch == '.' && !num_buf.is_empty() && !num_buf.contains('.')) {
            num_buf.push(ch);
        } else if !num_buf.is_empty() {
            break;
        }
    }
    num_buf.parse::<f64>().ok().filter(|v| *v > 0.0 && v.is_finite())
}

/// Upper bound on culinary quantities to avoid `f64 -> u64` saturation/overflow.
const MAX_SAFE_QUANTITY: f64 = 1e15;

/// Format a positive quantity into clean culinary fractions (`0.5` → `"½"`, `1.25` → `"1 ¼"`).
pub fn format_quantity(val: f64) -> String {
    if !val.is_finite() || val <= 0.0 {
        return "0".to_string();
    }
    if val >= MAX_SAFE_QUANTITY {
        return format!("{MAX_SAFE_QUANTITY:.0}");
    }
    const FRACS: &[(f64, &str)] = &[
        (1.0 / 8.0, "⅛"),
        (1.0 / 4.0, "¼"),
        (1.0 / 3.0, "⅓"),
        (3.0 / 8.0, "⅜"),
        (1.0 / 2.0, "½"),
        (5.0 / 8.0, "⅝"),
        (2.0 / 3.0, "⅔"),
        (3.0 / 4.0, "¾"),
        (7.0 / 8.0, "⅞"),
    ];
    let whole = val.floor() as u64;
    let frac = (val - (whole as f64)).clamp(0.0, 1.0);

    if frac < 0.04 {
        return whole.max(1).to_string();
    }
    if frac > 0.96 {
        return whole.saturating_add(1).to_string();
    }
    for (target, sym) in FRACS {
        if (frac - target).abs() <= 0.045 {
            return if whole == 0 {
                (*sym).to_string()
            } else {
                format!("{whole} {sym}")
            };
        }
    }
    let rounded = (val * 100.0).round() / 100.0;
    let s = format!("{rounded:.2}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

fn unicode_fraction_value(ch: char) -> Option<f64> {
    match ch {
        '¼' => Some(0.25),
        '½' => Some(0.5),
        '¾' => Some(0.75),
        '⅐' => Some(1.0 / 7.0),
        '⅑' => Some(1.0 / 9.0),
        '⅒' => Some(0.1),
        '⅓' => Some(1.0 / 3.0),
        '⅔' => Some(2.0 / 3.0),
        '⅕' => Some(0.2),
        '⅖' => Some(0.4),
        '⅗' => Some(0.6),
        '⅘' => Some(0.8),
        '⅙' => Some(1.0 / 6.0),
        '⅚' => Some(5.0 / 6.0),
        '⅛' => Some(0.125),
        '⅜' => Some(0.375),
        '⅝' => Some(0.625),
        '⅞' => Some(0.875),
        _ => None,
    }
}

/// Parse a leading numeric token (whole, decimal, ascii fraction `a/b`, unicode fraction `½`, or mixed `1 1/2` / `1½`).
/// Returns `(value, bytes_consumed)`.
pub fn parse_leading_quantity(s: &str) -> Option<(f64, usize)> {
    let trimmed_start = s.trim_start();
    let lead_ws = s.len() - trimmed_start.len();
    let bytes = trimmed_start.as_bytes();
    if trimmed_start.is_empty() {
        return None;
    }

    // Standalone unicode fraction at start
    let first_char = trimmed_start.chars().next()?;
    if let Some(v) = unicode_fraction_value(first_char) {
        return Some((v, lead_ws + first_char.len_utf8()));
    }

    if !first_char.is_ascii_digit() {
        return None;
    }

    let mut pos = 0;
    while pos < bytes.len() && (bytes[pos].is_ascii_digit() || bytes[pos] == b'.') {
        pos += 1;
    }
    let first_num: f64 = trimmed_start[..pos].parse().ok()?;
    if !first_num.is_finite() || first_num < 0.0 {
        return None;
    }

    // Check ASCII fraction `a/b`
    if pos < bytes.len() && bytes[pos] == b'/' {
        let mut denom_end = pos + 1;
        while denom_end < bytes.len() && bytes[denom_end].is_ascii_digit() {
            denom_end += 1;
        }
        if denom_end > pos + 1
            && let Ok(denom) = trimmed_start[pos + 1..denom_end].parse::<f64>()
            && denom.is_finite()
            && denom > 0.0
        {
            let ratio = first_num / denom;
            if ratio.is_finite() {
                return Some((ratio, lead_ws + denom_end));
            }
        }
    }

    // Check attached unicode fraction `1½`
    if let Some(ch) = trimmed_start[pos..].chars().next()
        && let Some(fv) = unicode_fraction_value(ch)
    {
        let sum = first_num + fv;
        if sum.is_finite() {
            return Some((sum, lead_ws + pos + ch.len_utf8()));
        }
    }

    // Check mixed number `1 1/2` or `1 ½`
    let after = &trimmed_start[pos..];
    let ws_len = after.len() - after.trim_start().len();
    if ws_len > 0 {
        let rest = &after[ws_len..];
        if let Some(ch) = rest.chars().next()
            && let Some(fv) = unicode_fraction_value(ch)
        {
            let sum = first_num + fv;
            if sum.is_finite() {
                return Some((sum, lead_ws + pos + ws_len + ch.len_utf8()));
            }
        }
        // Look for `digits/digits`
        let rb = rest.as_bytes();
        let mut n_end = 0;
        while n_end < rb.len() && rb[n_end].is_ascii_digit() {
            n_end += 1;
        }
        if n_end > 0 && n_end < rb.len() && rb[n_end] == b'/' {
            let mut d_end = n_end + 1;
            while d_end < rb.len() && rb[d_end].is_ascii_digit() {
                d_end += 1;
            }
            if d_end > n_end + 1
                && let (Ok(n), Ok(d)) = (
                    rest[..n_end].parse::<f64>(),
                    rest[n_end + 1..d_end].parse::<f64>(),
                )
                && n.is_finite()
                && d.is_finite()
                && d > 0.0
            {
                let sum = first_num + n / d;
                if sum.is_finite() {
                    return Some((sum, lead_ws + pos + ws_len + d_end));
                }
            }
        }
    }

    Some((first_num, lead_ws + pos))
}

/// Scale a single ingredient line by `factor` (e.g., `0.5`, `1.0`, `2.0`, `3.0`).
/// Subheadings (`### ...`) and lines without leading numbers are returned unchanged.
pub fn scale_ingredient_line(line: &str, factor: f64) -> String {
    if (factor - 1.0).abs() < 1e-6 || factor <= 0.0 || !factor.is_finite() {
        return line.to_string();
    }
    if line.trim_start().starts_with("### ") {
        return line.to_string();
    }
    let Some((first_val, consumed)) = parse_leading_quantity(line) else {
        return line.to_string();
    };
    let rest = &line[consumed..];

    // Check for range (`2-3 cloves garlic` or `2 to 3 cups`)
    let rest_trim = rest.trim_start();
    if let Some(after_dash) = rest_trim
        .strip_prefix('-')
        .or_else(|| rest_trim.strip_prefix('–'))
        .or_else(|| rest_trim.strip_prefix("to "))
        && let Some((second_val, consumed2)) = parse_leading_quantity(after_dash)
    {
        let sep = if rest_trim.starts_with("to ") {
            " to "
        } else {
            "-"
        };
        return format!(
            "{}{}{}{}",
            format_quantity(first_val * factor),
            sep,
            format_quantity(second_val * factor),
            &after_dash[consumed2..]
        );
    }

    format!("{}{}", format_quantity(first_val * factor), rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_scale_mixed_and_fractions() {
        assert_eq!(scale_ingredient_line("1 1/2 cups flour", 2.0), "3 cups flour");
        assert_eq!(scale_ingredient_line("½ tsp salt", 2.0), "1 tsp salt");
        assert_eq!(scale_ingredient_line("2-3 cloves garlic", 2.0), "4-6 cloves garlic");
        assert_eq!(scale_ingredient_line("1 cup sugar", 0.5), "½ cup sugar");
        assert_eq!(
            scale_ingredient_line("Salt and pepper to taste", 2.0),
            "Salt and pepper to taste"
        );
        assert_eq!(scale_ingredient_line("### Sauce", 2.0), "### Sauce");
    }

    #[test]
    fn test_parse_servings() {
        assert_eq!(parse_base_servings("4"), Some(4.0));
        assert_eq!(parse_base_servings("Serves 6-8"), Some(6.0));
        assert_eq!(parse_base_servings("about 12 cookies"), Some(12.0));
        assert_eq!(parse_base_servings("plenty"), None);
    }

    #[test]
    fn test_format_quantity_handles_extreme_and_non_finite_values() {
        assert_eq!(format_quantity(f64::NAN), "0");
        assert_eq!(format_quantity(f64::INFINITY), "0");
        assert_eq!(format_quantity(-5.0), "0");
        assert_eq!(format_quantity(1e30), "1000000000000000");
        assert_eq!(format_quantity(u64::MAX as f64), "1000000000000000");
        // Huge ingredient string must never panic or overflow
        let huge = format!("{} cups water", "9".repeat(400));
        assert_eq!(scale_ingredient_line(&huge, 2.0), huge);
    }
}
