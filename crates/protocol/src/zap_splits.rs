//! Pure NIP-57 Zap Splits (`["zap", <pubkey>, <relay>, <weight>]`) and
//! ZapRaiser (`["zapraiser", <amount_msats>]`) parsers, builders, and
//! largest-remainder satoshi allocator.

use crate::sort::CompactSortExt;
use nostr::event::Tag;
use nostr::key::PublicKey;

/// One recipient in a NIP-57 zap split.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZapSplit {
    /// 64-char lowercase hex pubkey of the split recipient.
    pub pubkey_hex: String,
    /// Optional relay hint for the recipient.
    pub relay_hint: Option<String>,
    /// Positive relative weight.
    pub weight: u64,
}

/// Exact satoshi share allocated to a split recipient.
#[derive(Clone, Debug, PartialEq)]
pub struct ZapSplitAllocation {
    pub split: ZapSplit,
    pub amount_sats: u64,
    pub percentage: f64,
}

/// Parse NIP-57 `["zap", <pubkey>, <relay>, <weight>]` tags from an event.
///
/// Invalid pubkeys and zero-weight entries are skipped. If no tag specifies a
/// weight, each valid recipient receives equal weight (`1`).
pub fn parse_zap_splits(tags: &[Tag]) -> Vec<ZapSplit> {
    const FRACTIONAL_SCALE: f64 = 1_000_000.0;
    let mut raw: Vec<(String, Option<String>, Option<f64>)> = Vec::new();
    for tag in tags {
        let slice = tag.as_slice();
        if slice.first().map(String::as_str) != Some("zap") {
            continue;
        }
        let Some(pk_raw) = slice.get(1).map(|s| s.trim()) else {
            continue;
        };
        let Ok(pk) = PublicKey::parse(pk_raw) else {
            continue;
        };
        let slot2 = slice.get(2).map(|s| s.trim());
        let slot2_is_relay = slot2.is_some_and(|s| s.starts_with("wss://") || s.starts_with("ws://"));
        let relay_hint = if slot2_is_relay {
            slot2.map(str::to_string)
        } else {
            None
        };
        // Standard 4-element `["zap", pubkey, relay, weight]` plus legacy
        // 3-element `["zap", pubkey, weight]` when slot 2 is a non-URL number.
        let weight = slice
            .get(3)
            .and_then(|s| s.trim().parse::<f64>().ok())
            .filter(|w| w.is_finite() && *w >= 0.0)
            .or_else(|| {
                if slice.len() == 3 && !slot2_is_relay {
                    slot2
                        .and_then(|s| s.parse::<f64>().ok())
                        .filter(|w| w.is_finite() && *w >= 0.0)
                } else {
                    None
                }
            });
        raw.push((pk.to_hex(), relay_hint, weight));
    }

    if raw.is_empty() {
        return Vec::new();
    }

    let any_explicit = raw.iter().any(|(_, _, w)| w.is_some());
    // Use fixed-point scaling only when any explicit weight is fractional (so
    // weights like `0.7 / 0.3` or `0.4 / 0.4 / 0.2` never round down to 0, while
    // integer weights retain their exact original integer magnitudes).
    let any_fractional = raw
        .iter()
        .filter_map(|(_, _, w)| *w)
        .any(|w| w > 0.0 && (w.fract().abs() > f64::EPSILON));

    let mut out = Vec::with_capacity(raw.len());
    for (pubkey_hex, relay_hint, weight_opt) in raw {
        let weight: u64 = match weight_opt {
            Some(w) if w > 0.0 => {
                if any_fractional {
                    let scaled = (w * FRACTIONAL_SCALE).round();
                    if scaled >= (u64::MAX as f64) {
                        u64::MAX / 1024
                    } else {
                        (scaled as u64).max(1)
                    }
                } else {
                    (w.round() as u64).max(1)
                }
            }
            Some(_) => continue, // explicit 0 weight excluded per NIP-57
            None if !any_explicit => 1,
            None => continue,
        };
        // Merge duplicate pubkeys by summing their weights.
        if let Some(existing) = out.iter_mut().find(|s: &&mut ZapSplit| s.pubkey_hex == pubkey_hex) {
            existing.weight = existing.weight.saturating_add(weight);
            if existing.relay_hint.is_none() {
                existing.relay_hint = relay_hint;
            }
        } else {
            out.push(ZapSplit {
                pubkey_hex,
                relay_hint,
                weight,
            });
        }
    }
    out
}

/// Allocate `total_sats` across `splits` using the largest-remainder (Hamilton)
/// method so `sum(alloc.amount_sats) == total_sats` exactly with zero dust loss.
pub fn compute_zap_split_allocations(
    splits: &[ZapSplit],
    total_sats: u64,
) -> Vec<ZapSplitAllocation> {
    if splits.is_empty() || total_sats == 0 {
        return Vec::new();
    }
    let total_weight: u128 = splits.iter().map(|s| s.weight as u128).sum();
    if total_weight == 0 {
        return Vec::new();
    }

    let mut items: Vec<(usize, u64, u128, f64)> = Vec::with_capacity(splits.len());
    let mut allocated_sum: u64 = 0;

    for (idx, split) in splits.iter().enumerate() {
        let numerator = (total_sats as u128).saturating_mul(split.weight as u128);
        let floor_sats = (numerator / total_weight) as u64;
        let remainder = numerator % total_weight;
        let pct = (split.weight as f64 / total_weight as f64) * 100.0;
        allocated_sum = allocated_sum.saturating_add(floor_sats);
        items.push((idx, floor_sats, remainder, pct));
    }

    let leftover = total_sats.saturating_sub(allocated_sum) as usize;
    if leftover > 0 {
        let mut order: Vec<usize> = (0..items.len()).collect();
        // Largest remainder first; break ties by larger weight, then original index.
        order.sort_compact_by(|&a, &b| {
            items[b]
                .2
                .cmp(&items[a].2)
                .then_with(|| splits[b].weight.cmp(&splits[a].weight))
                .then_with(|| a.cmp(&b))
        });
        for &slot in order.iter().take(leftover) {
            items[slot].1 = items[slot].1.saturating_add(1);
        }
    }

    items
        .into_iter()
        .map(|(idx, amount_sats, _, percentage)| ZapSplitAllocation {
            split: splits[idx].clone(),
            amount_sats,
            percentage,
        })
        .collect()
}

/// Build NIP-57 `["zap", <pubkey>, <relay>, <weight>]` tags for publishing.
pub fn build_zap_split_tags(splits: &[ZapSplit]) -> Vec<Tag> {
    splits
        .iter()
        .filter(|s| s.weight > 0 && PublicKey::parse(&s.pubkey_hex).is_ok())
        .map(|s| {
            Tag::custom(
                "zap",
                vec![
                    s.pubkey_hex.clone(),
                    s.relay_hint.clone().unwrap_or_default(),
                    s.weight.to_string(),
                ],
            )
        })
        .collect()
}

/// Parse a `["zapraiser", "<amount_msats>"]` tag into target satoshis.
pub fn parse_zapraiser_sats(tags: &[Tag]) -> Option<u64> {
    tags.iter().find_map(|tag| {
        let slice = tag.as_slice();
        if slice.first().map(String::as_str) != Some("zapraiser") {
            return None;
        }
        let msats = slice.get(1)?.trim().parse::<u64>().ok()?;
        if msats == 0 {
            return None;
        }
        Some(msats.div_ceil(1000))
    })
}

/// Build a `["zapraiser", "<amount_msats>"]` tag from a target satoshi goal.
pub fn build_zapraiser_tag(target_sats: u64) -> Tag {
    Tag::custom(
        "zapraiser",
        vec![target_sats.saturating_mul(1000).to_string()],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::key::Keys;

    fn pk_hex() -> String {
        Keys::generate().public_key().to_hex()
    }

    #[test]
    fn largest_remainder_preserves_exact_sat_sum() {
        let splits = vec![
            ZapSplit { pubkey_hex: pk_hex(), relay_hint: None, weight: 1 },
            ZapSplit { pubkey_hex: pk_hex(), relay_hint: None, weight: 1 },
            ZapSplit { pubkey_hex: pk_hex(), relay_hint: None, weight: 1 },
        ];
        let allocs = compute_zap_split_allocations(&splits, 100);
        let amounts: Vec<u64> = allocs.iter().map(|a| a.amount_sats).collect();
        assert_eq!(amounts, vec![34, 33, 33]);
        assert_eq!(amounts.iter().sum::<u64>(), 100);
    }

    #[test]
    fn parse_and_build_zap_splits_round_trips_and_merges_duplicates() {
        let a = pk_hex();
        let b = pk_hex();
        let tags = vec![
            Tag::custom(
                "zap",
                vec![a.clone(), "wss://relay.example".to_string(), "60".to_string()],
            ),
            Tag::custom(
                "zap",
                vec![b.clone(), "".to_string(), "30".to_string()],
            ),
            Tag::custom(
                "zap",
                vec![a.clone(), "".to_string(), "10".to_string()],
            ),
            Tag::custom(
                "zap",
                vec!["not-a-pubkey".to_string(), "".to_string(), "50".to_string()],
            ),
        ];

        let parsed = parse_zap_splits(&tags);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].pubkey_hex, a);
        assert_eq!(parsed[0].weight, 70);
        assert_eq!(parsed[0].relay_hint.as_deref(), Some("wss://relay.example"));
        assert_eq!(parsed[1].pubkey_hex, b);
        assert_eq!(parsed[1].weight, 30);

        let allocs = compute_zap_split_allocations(&parsed, 21);
        assert_eq!(allocs[0].amount_sats, 15);
        assert_eq!(allocs[1].amount_sats, 6);
        assert_eq!(allocs.iter().map(|x| x.amount_sats).sum::<u64>(), 21);

        let rebuilt = build_zap_split_tags(&parsed);
        assert_eq!(parse_zap_splits(&rebuilt), parsed);
    }

    #[test]
    fn zapraiser_tag_round_trips_msats_to_sats() {
        let tag = build_zapraiser_tag(50_000);
        assert_eq!(parse_zapraiser_sats(&[tag]), Some(50_000));
        assert_eq!(parse_zapraiser_sats(&[]), None);
        // Ceiling matches VerifiedZap::amount_sats()
        let sub_sat = Tag::custom("zapraiser", vec!["2099".to_string()]);
        assert_eq!(parse_zapraiser_sats(&[sub_sat]), Some(3));
    }

    #[test]
    fn parse_zap_splits_supports_three_element_weight_tags() {
        let a = pk_hex();
        let b = pk_hex();
        let tags = vec![
            Tag::custom("zap", vec![a.clone(), "3".to_string()]),
            Tag::custom(
                "zap",
                vec![b.clone(), "wss://relay.example".to_string(), "1".to_string()],
            ),
        ];
        let parsed = parse_zap_splits(&tags);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].pubkey_hex, a);
        assert_eq!(parsed[0].relay_hint, None);
        assert_eq!(parsed[0].weight, 3);
        assert_eq!(parsed[1].pubkey_hex, b);
        assert_eq!(parsed[1].weight, 1);
    }
}
