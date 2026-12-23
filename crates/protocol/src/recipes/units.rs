//! Pure-Rust culinary unit & oven temperature conversion (US ↔ Metric).

use super::scaling::{format_quantity, parse_leading_quantity};
use regex::Regex;
use std::sync::LazyLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum UnitSystem {
    #[default]
    Original,
    Us,
    Metric,
}

static TEMP_F_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(\d{2,3})\s*°?\s*(?:F|fahrenheit)\b").unwrap());
static TEMP_C_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(\d{2,3})\s*°?\s*(?:C|celsius)\b").unwrap());

/// Convert temperatures embedded inside direction text (`350°F` ↔ `175°C`).
pub fn convert_temperatures(text: &str, target: UnitSystem) -> String {
    match target {
        UnitSystem::Original => text.to_string(),
        UnitSystem::Metric => TEMP_F_RE
            .replace_all(text, |caps: &regex::Captures| {
                if let Ok(f) = caps[1].parse::<f64>() {
                    let c = ((f - 32.0) * 5.0 / 9.0 / 5.0).round() * 5.0;
                    format!("{:.0}°C", c)
                } else {
                    caps[0].to_string()
                }
            })
            .into_owned(),
        UnitSystem::Us => TEMP_C_RE
            .replace_all(text, |caps: &regex::Captures| {
                if let Ok(c) = caps[1].parse::<f64>() {
                    let f = ((c * 9.0 / 5.0 + 32.0) / 5.0).round() * 5.0;
                    format!("{:.0}°F", f)
                } else {
                    caps[0].to_string()
                }
            })
            .into_owned(),
    }
}

/// Convert an ingredient line between US and Metric culinary units.
pub fn convert_ingredient_line(line: &str, target: UnitSystem) -> String {
    if target == UnitSystem::Original || line.trim_start().starts_with("### ") {
        return line.to_string();
    }
    let Some((qty, consumed)) = parse_leading_quantity(line) else {
        return line.to_string();
    };
    let rest = line[consumed..].trim_start();
    let mut parts = rest.splitn(2, char::is_whitespace);
    let raw_unit = parts.next().unwrap_or("");
    let tail = parts.next().unwrap_or("");
    let unit_clean = raw_unit.trim_end_matches('.').to_ascii_lowercase();

    let converted: Option<(f64, &str)> = match target {
        UnitSystem::Metric => match unit_clean.as_str() {
            "cup" | "cups" => {
                let ml = qty * 236.588;
                if ml >= 1000.0 {
                    Some(((ml / 1000.0 * 10.0).round() / 10.0, "L"))
                } else {
                    Some(((ml / 5.0).round() * 5.0, "ml"))
                }
            }
            "tbsp" | "tablespoon" | "tablespoons" => Some(((qty * 15.0).round(), "ml")),
            "tsp" | "teaspoon" | "teaspoons" => Some(((qty * 5.0).round(), "ml")),
            "oz" | "ounce" | "ounces" => Some(((qty * 28.35).round(), "g")),
            "lb" | "lbs" | "pound" | "pounds" => {
                let g = qty * 453.592;
                if g >= 1000.0 {
                    Some(((g / 100.0).round() / 10.0, "kg"))
                } else {
                    Some(((g / 5.0).round() * 5.0, "g"))
                }
            }
            _ => None,
        },
        UnitSystem::Us => match unit_clean.as_str() {
            "ml" | "milliliter" | "milliliters" => {
                if qty >= 60.0 {
                    Some((qty / 236.588, "cups"))
                } else if qty >= 15.0 {
                    Some((qty / 15.0, "tbsp"))
                } else {
                    Some((qty / 5.0, "tsp"))
                }
            }
            "l" | "liter" | "liters" => Some((qty * 4.227, "cups")),
            "g" | "gram" | "grams" => {
                if qty >= 450.0 {
                    Some((qty / 453.592, "lb"))
                } else {
                    Some((qty / 28.35, "oz"))
                }
            }
            "kg" | "kilogram" | "kilograms" => Some((qty * 2.205, "lb")),
            _ => None,
        },
        UnitSystem::Original => None,
    };

    if let Some((new_qty, new_unit)) = converted {
        let q_str = if matches!(new_unit, "ml" | "g") {
            format!("{:.0}", new_qty.max(1.0))
        } else {
            format_quantity(new_qty)
        };
        if tail.is_empty() {
            format!("{q_str} {new_unit}")
        } else {
            format!("{q_str} {new_unit} {tail}")
        }
    } else {
        line.to_string()
    }
}

/// Pure temperature helper for Kitchen Tools drawer.
pub fn fahrenheit_to_celsius(f: f64) -> f64 {
    (f - 32.0) * 5.0 / 9.0
}

pub fn celsius_to_fahrenheit(c: f64) -> f64 {
    c * 9.0 / 5.0 + 32.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_unit_and_temp_conversions() {
        assert_eq!(
            convert_ingredient_line("2 cups flour", UnitSystem::Metric),
            "475 ml flour"
        );
        assert_eq!(
            convert_ingredient_line("1 lb chicken", UnitSystem::Metric),
            "455 g chicken"
        );
        assert_eq!(
            convert_temperatures("Bake at 350F for 20 minutes", UnitSystem::Metric),
            "Bake at 175°C for 20 minutes"
        );
        assert_eq!(
            convert_temperatures("Roast at 200°C", UnitSystem::Us),
            "Roast at 390°F"
        );
    }
}
