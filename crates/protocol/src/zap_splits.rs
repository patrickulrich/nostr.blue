//! Pure NIP-57 Zap Splits (`["zap", <pubkey>, <relay>, <weight>]`),
//! extended LN-address / NIP-A3 Lightning split recipients, and
//! ZapRaiser (`["zapraiser", <amount_msats>]`) parsers, builders, and
//! largest-remainder satoshi allocator.

use crate::sort::CompactSortExt;
use nostr::event::Tag;
use nostr::key::PublicKey;

/// One recipient in a standard NIP-57 pubkey zap split.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZapSplit {
    /// 64-char lowercase hex pubkey of the split recipient.
    pub pubkey_hex: String,
    /// Optional relay hint for the recipient.
    pub relay_hint: Option<String>,
    /// Positive relative weight.
    pub weight: u64,
}

/// Exact satoshi share allocated to a standard NIP-57 split recipient.
#[derive(Clone, Debug, PartialEq)]
pub struct ZapSplitAllocation {
    pub split: ZapSplit,
    pub amount_sats: u64,
    pub percentage: f64,
}

/// Resolved Lightning payment endpoint for a split recipient (`lud16` or `lud06`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum LightningSplitTarget {
    /// Lightning Address (`user@domain.tld`).
    Lud16(String),
    /// Bech32-encoded LNURL-pay endpoint (`lnurl1...`).
    Lud06(String),
}

impl LightningSplitTarget {
    /// Parse a Lightning payment target from a bare `lud16`, `lnurl1...`,
    /// `lightning:<target>`, `payto:lightning:<target>`, or RFC-8905
    /// `payto://lightning/<target>` string (including `ln` / `lnurl` aliases).
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return None;
        }
        let candidate = strip_lightning_scheme(trimmed)?;
        let decoded = if candidate.contains('%') {
            urlencoding::decode(candidate).ok()?.into_owned()
        } else {
            candidate.to_string()
        };
        let value = decoded.trim();
        if value.is_empty() || value.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return None;
        }

        if let Some(lud06) = parse_lud06(value) {
            return Some(Self::Lud06(lud06));
        }
        if let Some(lud16) = parse_lud16(value) {
            return Some(Self::Lud16(lud16));
        }
        None
    }

    pub fn as_lud16(&self) -> Option<&str> {
        match self {
            Self::Lud16(addr) => Some(addr.as_str()),
            Self::Lud06(_) => None,
        }
    }

    pub fn as_lud06(&self) -> Option<&str> {
        match self {
            Self::Lud16(_) => None,
            Self::Lud06(lnurl) => Some(lnurl.as_str()),
        }
    }

    /// Convert to `(lud16, lud06)` for LNURL preparation helpers.
    pub fn to_lud_pair(&self) -> (Option<String>, Option<String>) {
        match self {
            Self::Lud16(addr) => (Some(addr.clone()), None),
            Self::Lud06(lnurl) => (None, Some(lnurl.clone())),
        }
    }

    /// Displayable address string (either `user@domain` or lowercase `lnurl1...`).
    pub fn display_address(&self) -> &str {
        match self {
            Self::Lud16(addr) | Self::Lud06(addr) => addr.as_str(),
        }
    }

    /// Canonical lowercase key used for recipient deduplication.
    pub fn canonical_key(&self) -> String {
        match self {
            Self::Lud16(addr) => format!("lud16:{}", addr.to_ascii_lowercase()),
            Self::Lud06(lnurl) => format!("lud06:{}", lnurl.to_ascii_lowercase()),
        }
    }
}

/// Extended NIP-57 / NIP-A3 zap split recipient supporting both standard
/// pubkey-addressed splits and LN-address-only / NIP-A3 Lightning targets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZapSplitRecipient {
    /// 64-char lowercase hex pubkey when targeting a Nostr identity, or `None`
    /// for LN-address-only / NIP-A3-only split recipients.
    pub pubkey_hex: Option<String>,
    /// Optional relay hint for NIP-57 pubkey recipients.
    pub relay_hint: Option<String>,
    /// Optional explicit Lightning target carried on the split tag (primary target
    /// for LN-only recipients, or fallback when a pubkey recipient lacks profile
    /// `lud16`/`lud06` and NIP-A3 Lightning metadata).
    pub lightning_target: Option<LightningSplitTarget>,
    /// Positive relative weight.
    pub weight: u64,
}

impl ZapSplitRecipient {
    /// Lift a standard NIP-57 [`ZapSplit`] into a [`ZapSplitRecipient`].
    pub fn from_zap_split(split: &ZapSplit) -> Self {
        Self {
            pubkey_hex: Some(split.pubkey_hex.clone()),
            relay_hint: split.relay_hint.clone(),
            lightning_target: None,
            weight: split.weight,
        }
    }

    /// Downgrade to a standard NIP-57 [`ZapSplit`] when a pubkey is present.
    pub fn to_zap_split(&self) -> Option<ZapSplit> {
        let pubkey_hex = self.pubkey_hex.clone()?;
        Some(ZapSplit {
            pubkey_hex,
            relay_hint: self.relay_hint.clone(),
            weight: self.weight,
        })
    }

    /// Returns `true` for LN-address-only / NIP-A3-only recipients with no Nostr pubkey.
    pub fn is_lightning_only(&self) -> bool {
        self.pubkey_hex.is_none() && self.lightning_target.is_some()
    }

    /// Stable deduplication key across pubkey and LN-only recipients.
    pub fn dedup_key(&self) -> String {
        if let Some(ref pk) = self.pubkey_hex {
            format!("pk:{}", pk.to_ascii_lowercase())
        } else if let Some(ref lt) = self.lightning_target {
            lt.canonical_key()
        } else {
            String::new()
        }
    }

    /// Resolve the effective Lightning target for this split recipient using
    /// recipient-authoritative precedence:
    /// 1. Recipient kind-0 `lud16`
    /// 2. Recipient kind-0 `lud06`
    /// 3. Recipient NIP-A3 (`kind:10133`) Lightning target
    /// 4. Explicit `lightning_target` metadata carried on the split tag
    pub fn resolve_lightning_target(
        &self,
        profile_lud16: Option<&str>,
        profile_lud06: Option<&str>,
        nipa3_lightning: Option<&LightningSplitTarget>,
    ) -> Option<LightningSplitTarget> {
        if self.pubkey_hex.is_none() {
            return self.lightning_target.clone();
        }
        if let Some(addr) = profile_lud16.and_then(parse_lud16) {
            return Some(LightningSplitTarget::Lud16(addr));
        }
        if let Some(lnurl) = profile_lud06.and_then(parse_lud06) {
            return Some(LightningSplitTarget::Lud06(lnurl));
        }
        if let Some(nipa3) = nipa3_lightning {
            return Some(nipa3.clone());
        }
        self.lightning_target.clone()
    }
}

/// Exact satoshi share allocated to a [`ZapSplitRecipient`].
#[derive(Clone, Debug, PartialEq)]
pub struct ZapSplitRecipientAllocation {
    pub recipient: ZapSplitRecipient,
    pub amount_sats: u64,
    pub percentage: f64,
}

fn strip_lightning_scheme(input: &str) -> Option<&str> {
    let lower = input.to_ascii_lowercase();
    for prefix in [
        "payto://lightning/",
        "payto://lnurl/",
        "payto://ln/",
        "payto:lightning:",
        "payto:lnurl:",
        "payto:ln:",
        "lightning://",
        "lightning:",
    ] {
        if lower.starts_with(prefix) {
            let rest = &input[prefix.len()..];
            // Strip any accidental query fragment on URI schemes so hostile tags cannot smuggle params.
            if rest.contains('?') || rest.contains('#') {
                return None;
            }
            return Some(rest);
        }
    }
    // Reject unrelated URI schemes (`bitcoin:`, `https://`, `payto:bitcoin:`, etc.).
    if input.contains(':') {
        return None;
    }
    Some(input)
}

fn parse_lud16(raw: &str) -> Option<String> {
    let value = raw.trim();
    if value.is_empty() || value.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let (local, domain) = value.split_once('@')?;
    if domain.contains('@')
        || local.is_empty()
        || local.len() > 64
        || local.starts_with('.')
        || local.ends_with('.')
        || local.contains("..")
        || !local
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+'))
    {
        return None;
    }
    let canonical_domain = crate::validation::validate_public_domain(domain).ok()?;
    let labels: Vec<&str> = canonical_domain.split('.').collect();
    if labels.len() < 2 {
        return None;
    }
    if labels.iter().any(|label| {
        label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    }) {
        return None;
    }
    let tld = labels[labels.len() - 1];
    if tld.len() < 2
        || !(tld.bytes().all(|b| b.is_ascii_lowercase()) || tld.starts_with("xn--"))
    {
        return None;
    }
    Some(format!("{local}@{canonical_domain}"))
}

fn parse_lud06(raw: &str) -> Option<String> {
    let value = raw.trim();
    let lower = value.to_ascii_lowercase();
    if !lower.starts_with("lnurl1") || !(11..=1024).contains(&value.len()) {
        return None;
    }
    let (hrp, data) = bech32::decode(&lower).ok()?;
    if !hrp.as_str().eq_ignore_ascii_case("lnurl") || data.is_empty() {
        return None;
    }
    let decoded_url = String::from_utf8(data).ok()?;
    let parsed = url::Url::parse(decoded_url.trim()).ok()?;
    if parsed.scheme() != "https" || !crate::validation::is_public_host(&parsed) {
        return None;
    }
    Some(lower)
}

/// Extract the first valid Lightning target (`lud16` or `lud06`) from NIP-A3
/// `["payto", "lightning" | "ln" | "lnurl", "<address>"]` tags.
pub fn parse_nipa3_lightning_target(tags: &[Tag]) -> Option<LightningSplitTarget> {
    for tag in tags {
        let slice = tag.as_slice();
        if slice.first().map(String::as_str) != Some("payto") {
            continue;
        }
        let Some(raw_type) = slice.get(1).map(|s| s.trim().to_ascii_lowercase()) else {
            continue;
        };
        if !matches!(raw_type.as_str(), "lightning" | "ln" | "lnurl") {
            continue;
        }
        let Some(raw_addr) = slice.get(2) else {
            continue;
        };
        if let Some(target) = LightningSplitTarget::parse(raw_addr) {
            return Some(target);
        }
    }
    None
}

fn scale_weights(raw_weights: &[Option<f64>]) -> Vec<Option<u64>> {
    const FRACTIONAL_SCALE: f64 = 1_000_000.0;
    let any_explicit = raw_weights.iter().any(Option::is_some);
    // Use fixed-point scaling only when any explicit weight is fractional (so
    // weights like `0.7 / 0.3` or `0.4 / 0.4 / 0.2` never round down to 0, while
    // integer weights retain their exact original integer magnitudes).
    let any_fractional = raw_weights
        .iter()
        .filter_map(|w| *w)
        .any(|w| w > 0.0 && (w.fract().abs() > f64::EPSILON));

    raw_weights
        .iter()
        .map(|weight_opt| match weight_opt {
            Some(w) if *w > 0.0 => {
                if any_fractional {
                    let scaled = (*w * FRACTIONAL_SCALE).round();
                    if scaled >= (u64::MAX as f64) {
                        Some(u64::MAX / 1024)
                    } else {
                        Some((scaled as u64).max(1))
                    }
                } else {
                    Some((w.round() as u64).max(1))
                }
            }
            Some(_) => None, // explicit 0 weight excluded per NIP-57
            None if !any_explicit => Some(1),
            None => None,
        })
        .collect()
}

fn parse_weight_slot(raw: Option<&str>) -> Option<f64> {
    raw.and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|w| w.is_finite() && *w >= 0.0)
}

/// Parse NIP-57 `["zap", <pubkey>, <relay>, <weight>]` tags from an event.
///
/// Invalid pubkeys and zero-weight entries are skipped. If no tag specifies a
/// weight, each valid recipient receives equal weight (`1`).
pub fn parse_zap_splits(tags: &[Tag]) -> Vec<ZapSplit> {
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
        let weight = parse_weight_slot(slice.get(3).map(String::as_str)).or_else(|| {
            if slice.len() == 3 && !slot2_is_relay {
                parse_weight_slot(slot2)
            } else {
                None
            }
        });
        raw.push((pk.to_hex(), relay_hint, weight));
    }

    if raw.is_empty() {
        return Vec::new();
    }

    let weights_raw: Vec<Option<f64>> = raw.iter().map(|(_, _, w)| *w).collect();
    let scaled = scale_weights(&weights_raw);

    let mut out = Vec::with_capacity(raw.len());
    for ((pubkey_hex, relay_hint, _), weight_opt) in raw.into_iter().zip(scaled) {
        let Some(weight) = weight_opt else {
            continue;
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

/// Parse both standard NIP-57 pubkey splits and extended LN-address / NIP-A3
/// Lightning split recipients from event tags.
///
/// Supported tag forms:
/// - `["zap", "<pubkey>", "<relay>", "<weight>"]` (standard NIP-57)
/// - `["zap", "<pubkey>", "<weight>"]` (3-element legacy)
/// - `["zap", "<pubkey>", "<relay>", "<weight>", "<lud16|lnurl|lightning:...|payto:lightning:...>"]`
///   (pubkey recipient with explicit Lightning fallback metadata)
/// - `["zap", "<pubkey>", "<lud16|lnurl|lightning:...|payto:lightning:...>", "<weight>"]`
///   (pubkey recipient with explicit Lightning fallback in slot 2)
/// - `["zap", "<lud16|lnurl|lightning:...|payto:lightning:...>", "<relay_or_empty>", "<weight>"]`
/// - `["zap", "<lud16|lnurl|lightning:...|payto:lightning:...>", "<weight>"]`
/// - `["zap", "<lud16|lnurl|lightning:...|payto:lightning:...>"]`
pub fn parse_zap_split_recipients(tags: &[Tag]) -> Vec<ZapSplitRecipient> {
    type RawSplitRecipient = (
        Option<String>,
        Option<String>,
        Option<LightningSplitTarget>,
        Option<f64>,
    );
    let mut raw: Vec<RawSplitRecipient> = Vec::new();

    for tag in tags {
        let slice = tag.as_slice();
        if slice.first().map(String::as_str) != Some("zap") {
            continue;
        }
        let Some(target_raw) = slice.get(1).map(|s| s.trim()) else {
            continue;
        };

        let (pubkey_hex, mut lightning_target) = if let Ok(pk) = PublicKey::parse(target_raw) {
            (Some(pk.to_hex()), None)
        } else if let Some(lt) = LightningSplitTarget::parse(target_raw) {
            (None, Some(lt))
        } else {
            continue;
        };

        let slot2 = slice.get(2).map(|s| s.trim());
        let slot2_is_relay = slot2.is_some_and(|s| s.starts_with("wss://") || s.starts_with("ws://"));
        let relay_hint = if slot2_is_relay {
            slot2.map(str::to_string)
        } else {
            None
        };
        if pubkey_hex.is_some()
            && !slot2_is_relay
            && lightning_target.is_none()
            && let Some(s2) = slot2
            && let Some(lt) = LightningSplitTarget::parse(s2)
        {
            lightning_target = Some(lt);
        }
        // Optional explicit Lightning fallback in slot 4 (e.g. `["zap", pk, relay, weight, lud16]`).
        if lightning_target.is_none()
            && let Some(s4) = slice.get(4)
            && let Some(lt) = LightningSplitTarget::parse(s4)
        {
            lightning_target = Some(lt);
        }

        let weight = parse_weight_slot(slice.get(3).map(String::as_str)).or_else(|| {
            if slice.len() == 3
                && !slot2_is_relay
                && (lightning_target.is_none() || pubkey_hex.is_none())
            {
                parse_weight_slot(slot2)
            } else {
                None
            }
        });

        raw.push((pubkey_hex, relay_hint, lightning_target, weight));
    }

    if raw.is_empty() {
        return Vec::new();
    }

    let weights_raw: Vec<Option<f64>> = raw.iter().map(|(_, _, _, w)| *w).collect();
    let scaled = scale_weights(&weights_raw);

    let mut out: Vec<ZapSplitRecipient> = Vec::with_capacity(raw.len());
    for ((pubkey_hex, relay_hint, lightning_target, _), weight_opt) in raw.into_iter().zip(scaled) {
        let Some(weight) = weight_opt else {
            continue;
        };
        let candidate = ZapSplitRecipient {
            pubkey_hex,
            relay_hint,
            lightning_target,
            weight,
        };
        let key = candidate.dedup_key();
        if let Some(existing) = out.iter_mut().find(|r| r.dedup_key() == key) {
            existing.weight = existing.weight.saturating_add(candidate.weight);
            if existing.relay_hint.is_none() {
                existing.relay_hint = candidate.relay_hint;
            }
            if existing.lightning_target.is_none() {
                existing.lightning_target = candidate.lightning_target;
            }
        } else {
            out.push(candidate);
        }
    }
    out
}

fn allocate_weights_hamilton(weights: &[u64], total_sats: u64) -> Vec<(u64, f64)> {
    if weights.is_empty() || total_sats == 0 {
        return Vec::new();
    }
    let total_weight: u128 = weights.iter().map(|&w| w as u128).sum();
    if total_weight == 0 {
        return Vec::new();
    }

    let mut items: Vec<(usize, u64, u128, f64)> = Vec::with_capacity(weights.len());
    let mut allocated_sum: u64 = 0;

    for (idx, &weight) in weights.iter().enumerate() {
        let numerator = (total_sats as u128).saturating_mul(weight as u128);
        let floor_sats = (numerator / total_weight) as u64;
        let remainder = numerator % total_weight;
        let pct = (weight as f64 / total_weight as f64) * 100.0;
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
                .then_with(|| weights[b].cmp(&weights[a]))
                .then_with(|| a.cmp(&b))
        });
        for &slot in order.iter().take(leftover) {
            items[slot].1 = items[slot].1.saturating_add(1);
        }
    }

    items
        .into_iter()
        .map(|(_, amount_sats, _, percentage)| (amount_sats, percentage))
        .collect()
}

/// Allocate `total_sats` across `splits` using the largest-remainder (Hamilton)
/// method so `sum(alloc.amount_sats) == total_sats` exactly with zero dust loss.
pub fn compute_zap_split_allocations(
    splits: &[ZapSplit],
    total_sats: u64,
) -> Vec<ZapSplitAllocation> {
    let weights: Vec<u64> = splits.iter().map(|s| s.weight).collect();
    allocate_weights_hamilton(&weights, total_sats)
        .into_iter()
        .enumerate()
        .map(|(idx, (amount_sats, percentage))| ZapSplitAllocation {
            split: splits[idx].clone(),
            amount_sats,
            percentage,
        })
        .collect()
}

/// Allocate `total_sats` across extended [`ZapSplitRecipient`] entries using
/// the largest-remainder (Hamilton) method so `sum(alloc.amount_sats) == total_sats`.
pub fn compute_zap_split_recipient_allocations(
    recipients: &[ZapSplitRecipient],
    total_sats: u64,
) -> Vec<ZapSplitRecipientAllocation> {
    let weights: Vec<u64> = recipients.iter().map(|r| r.weight).collect();
    allocate_weights_hamilton(&weights, total_sats)
        .into_iter()
        .enumerate()
        .map(|(idx, (amount_sats, percentage))| ZapSplitRecipientAllocation {
            recipient: recipients[idx].clone(),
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

/// Build `["zap", ...]` tags for extended [`ZapSplitRecipient`] entries
/// (supporting both NIP-57 pubkey splits and LN-address / NIP-A3 splits).
pub fn build_zap_split_recipient_tags(recipients: &[ZapSplitRecipient]) -> Vec<Tag> {
    recipients
        .iter()
        .filter_map(|r| {
            if r.weight == 0 {
                return None;
            }
            if let Some(ref pk) = r.pubkey_hex {
                PublicKey::parse(pk).ok()?;
                let mut values = vec![
                    pk.clone(),
                    r.relay_hint.clone().unwrap_or_default(),
                    r.weight.to_string(),
                ];
                if let Some(ref lt) = r.lightning_target {
                    values.push(lt.display_address().to_string());
                }
                Some(Tag::custom("zap", values))
            } else {
                let lt = r.lightning_target.as_ref()?;
                Some(Tag::custom(
                    "zap",
                    vec![
                        lt.display_address().to_string(),
                        String::new(),
                        r.weight.to_string(),
                    ],
                ))
            }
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

    fn sample_lnurl_bech32() -> String {
        let hrp = bech32::Hrp::parse_unchecked("lnurl");
        bech32::encode::<bech32::Bech32>(hrp, b"https://lnurl.example/.well-known/lnurlp/alice")
            .unwrap()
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

    #[test]
    fn lightning_split_target_parses_lud16_lnurl_and_nipa3_schemes() {
        let lnurl = sample_lnurl_bech32();
        assert_eq!(
            LightningSplitTarget::parse("alice@example.com"),
            Some(LightningSplitTarget::Lud16("alice@example.com".to_string()))
        );
        assert_eq!(
            LightningSplitTarget::parse("lightning:alice@EXAMPLE.COM"),
            Some(LightningSplitTarget::Lud16("alice@example.com".to_string()))
        );
        assert_eq!(
            LightningSplitTarget::parse("payto:lightning:alice@example.com"),
            Some(LightningSplitTarget::Lud16("alice@example.com".to_string()))
        );
        assert_eq!(
            LightningSplitTarget::parse("payto://lightning/alice%40example.com"),
            Some(LightningSplitTarget::Lud16("alice@example.com".to_string()))
        );
        assert_eq!(
            LightningSplitTarget::parse(&format!("payto:lnurl:{lnurl}")),
            Some(LightningSplitTarget::Lud06(lnurl.clone()))
        );
        assert_eq!(
            LightningSplitTarget::parse(&format!("lightning:{}", lnurl.to_uppercase())),
            Some(LightningSplitTarget::Lud06(lnurl))
        );
        // Reject private hosts, query smuggling, and non-Lightning schemes.
        assert_eq!(LightningSplitTarget::parse("alice@localhost"), None);
        assert_eq!(LightningSplitTarget::parse("alice@127.0.0.1"), None);
        assert_eq!(
            LightningSplitTarget::parse("lightning:alice@example.com?amount=999"),
            None
        );
        assert_eq!(
            LightningSplitTarget::parse("bitcoin:bc1qxq66e0t8d7ugdecwnmv58e90tpry23nc84pg9k"),
            None
        );
        assert_eq!(LightningSplitTarget::parse("not-a-target"), None);
    }

    #[test]
    fn parse_zap_split_recipients_supports_mixed_pubkey_ln_only_and_nipa3_fallbacks() {
        let alice_pk = pk_hex();
        let bob_pk = pk_hex();
        let lnurl = sample_lnurl_bech32();
        let tags = vec![
            // Pubkey + relay + weight + explicit fallback LN address in slot 4
            Tag::custom(
                "zap",
                vec![
                    alice_pk.clone(),
                    "wss://relay.example".to_string(),
                    "50".to_string(),
                    "payto:lightning:alice@example.com".to_string(),
                ],
            ),
            // Pubkey + explicit LN fallback in slot 2 + weight
            Tag::custom(
                "zap",
                vec![
                    bob_pk.clone(),
                    "lightning:bob@example.org".to_string(),
                    "25".to_string(),
                ],
            ),
            // LN-address-only recipient (3-element)
            Tag::custom(
                "zap",
                vec!["carol@example.net".to_string(), "15".to_string()],
            ),
            // Duplicate LN-address-only via `payto:lightning:` merges weights!
            Tag::custom(
                "zap",
                vec![
                    "payto:lightning:CAROL@EXAMPLE.NET".to_string(),
                    "".to_string(),
                    "5".to_string(),
                ],
            ),
            // LNURL-only recipient
            Tag::custom("zap", vec![format!("lightning:{lnurl}"), "5".to_string()]),
        ];

        let parsed = parse_zap_split_recipients(&tags);
        assert_eq!(parsed.len(), 4);

        assert_eq!(parsed[0].pubkey_hex.as_deref(), Some(alice_pk.as_str()));
        assert_eq!(parsed[0].relay_hint.as_deref(), Some("wss://relay.example"));
        assert_eq!(
            parsed[0].lightning_target,
            Some(LightningSplitTarget::Lud16("alice@example.com".to_string()))
        );
        assert_eq!(parsed[0].weight, 50);

        assert_eq!(parsed[1].pubkey_hex.as_deref(), Some(bob_pk.as_str()));
        assert_eq!(parsed[1].relay_hint, None);
        assert_eq!(
            parsed[1].lightning_target,
            Some(LightningSplitTarget::Lud16("bob@example.org".to_string()))
        );
        assert_eq!(parsed[1].weight, 25);

        assert!(parsed[2].is_lightning_only());
        assert_eq!(
            parsed[2].lightning_target,
            Some(LightningSplitTarget::Lud16("carol@example.net".to_string()))
        );
        assert_eq!(parsed[2].weight, 20);

        assert!(parsed[3].is_lightning_only());
        assert_eq!(parsed[3].lightning_target, Some(LightningSplitTarget::Lud06(lnurl)));
        assert_eq!(parsed[3].weight, 5);

        let allocs = compute_zap_split_recipient_allocations(&parsed, 100);
        assert_eq!(
            allocs.iter().map(|a| a.amount_sats).collect::<Vec<_>>(),
            vec![50, 25, 20, 5]
        );
        assert_eq!(allocs.iter().map(|a| a.amount_sats).sum::<u64>(), 100);

        let rebuilt = build_zap_split_recipient_tags(&parsed);
        assert_eq!(parse_zap_split_recipients(&rebuilt), parsed);
    }

    #[test]
    fn recipient_lightning_resolution_prefers_profile_then_nipa3_then_tag_fallback() {
        let pk = pk_hex();
        let tag_fallback = LightningSplitTarget::Lud16("fallback@example.com".to_string());
        let nipa3_target = LightningSplitTarget::Lud16("nipa3@example.org".to_string());
        let recipient = ZapSplitRecipient {
            pubkey_hex: Some(pk),
            relay_hint: None,
            lightning_target: Some(tag_fallback.clone()),
            weight: 10,
        };

        // 1. Profile lud16 wins over NIP-A3 and tag fallback
        assert_eq!(
            recipient.resolve_lightning_target(
                Some("profile@example.net"),
                None,
                Some(&nipa3_target),
            ),
            Some(LightningSplitTarget::Lud16("profile@example.net".to_string()))
        );
        // 2. Profile lud06 wins when lud16 absent
        let lnurl = sample_lnurl_bech32();
        assert_eq!(
            recipient.resolve_lightning_target(None, Some(&lnurl), Some(&nipa3_target)),
            Some(LightningSplitTarget::Lud06(lnurl))
        );
        // 3. NIP-A3 kind:10133 target wins when profile lacks lud16/lud06
        assert_eq!(
            recipient.resolve_lightning_target(None, None, Some(&nipa3_target)),
            Some(nipa3_target)
        );
        // 4. Explicit tag fallback rescues split when profile and NIP-A3 lack Lightning
        assert_eq!(
            recipient.resolve_lightning_target(None, None, None),
            Some(tag_fallback)
        );

        // 5. NIP-A3 tag extractor recognizes `lightning`, `ln`, `lnurl` aliases
        let nipa3_tags = vec![
            Tag::custom("payto", vec!["bitcoin".to_string(), "bc1qtest".to_string()]),
            Tag::custom("payto", vec!["ln".to_string(), "tips@example.com".to_string()]),
        ];
        assert_eq!(
            parse_nipa3_lightning_target(&nipa3_tags),
            Some(LightningSplitTarget::Lud16("tips@example.com".to_string()))
        );
    }
}
