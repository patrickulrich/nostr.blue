//! Live L1 fee-rate presets, quiet-mempool outlier anchoring, and high-fee warnings.
//!
//! Mirrors Scruple L1 policy:
//! - Quiet mempools (`< 500,000` bytes, half a block) anchor presets at `1× / 2× / 5×`
//!   minimum relay fee so a few extreme-fee spam transactions cannot steer users into overpaying.
//! - Auto-suggested presets are hard-capped at `100×` minimum relay fee.
//! - `is_high_fee(fee, amount)` triggers when `fee > 0.01 XSL` or `fee > 5%` of send amount.

use serde::{Deserialize, Serialize};

use crate::{GRAINS_PER_SCRUPLE, MIN_RELAY_FEE_PER_BYTE};

/// Scruple L1 maximum block size in bytes (`1 MB`).
pub const MAX_BLOCK_SIZE_BYTES: usize = 1_000_000;
/// Quiet-mempool threshold (`500 KB` = half a block).
pub const QUIET_MEMPOOL_BYTES: usize = MAX_BLOCK_SIZE_BYTES / 2;
/// Maximum automatic preset multiplier above minimum relay fee.
pub const MAX_AUTO_FEE_MULTIPLIER: u64 = 100;
/// Absolute high-fee warning threshold (`0.01 XSL = 1,000,000 grains`).
pub const HIGH_FEE_ABSOLUTE_GRAINS: u64 = GRAINS_PER_SCRUPLE / 100;

/// Returns `true` when `fee` is suspiciously high relative to the send: more than `5%` of
/// `amount` OR more than [`HIGH_FEE_ABSOLUTE_GRAINS`] (`0.01 XSL`).
pub fn is_high_fee(fee: u64, amount: u64) -> bool {
    if fee > HIGH_FEE_ABSOLUTE_GRAINS {
        return true;
    }
    (fee as u128) * 20 > amount as u128
}

/// One bucket returned by `mempool.get_fee_histogram`: `[fee_rate_gr_per_byte, cumulative_or_bucket_bytes]`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FeeHistogramEntry {
    pub fee_rate_per_byte: f64,
    pub bytes: u64,
}

/// Live L1 fee-rate presets in `grains/byte` (`Eco` / `Normal` / `Priority`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeeRatePresets {
    pub min: u64,
    pub normal: u64,
    pub priority: u64,
    pub mempool_txs: usize,
    pub mempool_bytes: u64,
}

impl Default for FeeRatePresets {
    fn default() -> Self {
        Self::quiet_defaults(MIN_RELAY_FEE_PER_BYTE, 0, 0)
    }
}

impl FeeRatePresets {
    pub fn quiet_defaults(min_relay_fee: u64, mempool_txs: usize, mempool_bytes: u64) -> Self {
        let min = min_relay_fee.max(MIN_RELAY_FEE_PER_BYTE).max(1);
        Self {
            min,
            normal: (min.saturating_mul(2)).max(2),
            priority: (min.saturating_mul(5)).max(5),
            mempool_txs,
            mempool_bytes,
        }
    }

    /// Derive outlier-resistant `Eco / Normal / Priority` presets from `scruple-electrum`'s
    /// `blockchain.estimatefee` (`[1]`, `[3]`, `[6]`) and `mempool.get_fee_histogram`.
    ///
    /// Note: `scruple-electrum` returns cumulative byte counts sorted descending by fee rate
    /// (`[[rate_hi, cum_hi], ..., [rate_lo, total_bytes]]`). We convert cumulative counts into
    /// exact per-bin deltas before evaluating `QUIET_MEMPOOL_BYTES` and percentiles.
    pub fn from_electrum_signals(
        min_relay_fee: u64,
        est_1_block: Option<u64>,
        est_3_block: Option<u64>,
        est_6_block: Option<u64>,
        histogram: &[FeeHistogramEntry],
        mempool_txs: usize,
    ) -> Self {
        let min = min_relay_fee.max(MIN_RELAY_FEE_PER_BYTE).max(1);
        let (total_bytes, per_bin_deltas) = histogram_per_bin_deltas(histogram);

        if total_bytes < QUIET_MEMPOOL_BYTES as u64 {
            return Self::quiet_defaults(min, mempool_txs, total_bytes);
        }

        let cap = min.saturating_mul(MAX_AUTO_FEE_MULTIPLIER);
        let eco = est_6_block.unwrap_or(min).clamp(min, cap);
        let hist_p50 = weighted_histogram_percentile(&per_bin_deltas, 0.50);
        let hist_p90 = weighted_histogram_percentile(&per_bin_deltas, 0.90);

        let raw_normal = est_3_block
            .or(hist_p50)
            .unwrap_or_else(|| min.saturating_mul(2));
        let normal = raw_normal.max(eco).clamp(min, cap);

        let raw_priority = est_1_block
            .or(hist_p90)
            .unwrap_or_else(|| normal.saturating_add(1));
        let priority = raw_priority.max(normal.saturating_add(1)).clamp(min, cap);

        Self {
            min: eco,
            normal,
            priority,
            mempool_txs,
            mempool_bytes: total_bytes,
        }
    }
}

/// Convert `scruple-electrum`'s cumulative `mempool.get_fee_histogram` entries into
/// `(total_bytes, per_bin_deltas)` where `per_bin_deltas` contains `(fee_rate, delta_bytes)`.
fn histogram_per_bin_deltas(histogram: &[FeeHistogramEntry]) -> (u64, Vec<(f64, u64)>) {
    let mut entries: Vec<(f64, u64)> = histogram
        .iter()
        .filter(|e| e.fee_rate_per_byte.is_finite() && e.fee_rate_per_byte > 0.0 && e.bytes > 0)
        .map(|e| (e.fee_rate_per_byte, e.bytes))
        .collect();
    if entries.is_empty() {
        return (0, Vec::new());
    }
    // Sort descending by fee rate (matching wire order); for equal rates place smaller cum first.
    entries.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

    let mut prev_cum = 0u64;
    let mut total_bytes = 0u64;
    let mut deltas = Vec::with_capacity(entries.len());
    for (rate, cum) in entries {
        let delta = cum.saturating_sub(prev_cum);
        prev_cum = prev_cum.max(cum);
        total_bytes = total_bytes.max(cum);
        if delta > 0 {
            deltas.push((rate, delta));
        }
    }
    (total_bytes, deltas)
}

fn weighted_histogram_percentile(per_bin_deltas: &[(f64, u64)], p: f64) -> Option<u64> {
    if per_bin_deltas.is_empty() {
        return None;
    }
    let mut entries: Vec<(f64, u64)> = per_bin_deltas.to_vec();
    entries.sort_by(|a, b| a.0.total_cmp(&b.0));
    let total: u64 = entries.iter().fold(0u64, |acc, (_, b)| acc.saturating_add(*b));
    if total == 0 {
        return None;
    }
    let target = ((total as f64) * p.clamp(0.0, 1.0)).ceil() as u64;
    let mut acc = 0u64;
    for (rate, bytes) in entries {
        acc = acc.saturating_add(bytes);
        if acc >= target {
            return Some((rate.ceil() as u64).max(1));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_mempool_outlier_stays_anchored() {
        let hist = vec![FeeHistogramEntry {
            fee_rate_per_byte: 10_000.0,
            bytes: 400,
        }];
        let p = FeeRatePresets::from_electrum_signals(1, Some(10_000), Some(5_000), Some(1), &hist, 1);
        assert_eq!(p.min, 1);
        assert_eq!(p.normal, 2);
        assert_eq!(p.priority, 5);
    }

    #[test]
    fn congested_mempool_uses_estimates_and_respects_100x_cap() {
        let hist = vec![
            FeeHistogramEntry {
                fee_rate_per_byte: 500.0,
                bytes: 600_000,
            },
            FeeHistogramEntry {
                fee_rate_per_byte: 1_000.0,
                bytes: 400_000,
            },
        ];
        let p = FeeRatePresets::from_electrum_signals(1, Some(900), Some(400), Some(10), &hist, 250);
        assert_eq!(p.min, 10);
        assert_eq!(p.normal, 100);
        assert_eq!(p.priority, 100);
    }

    #[test]
    fn high_fee_threshold_matches_policy() {
        let xsl = GRAINS_PER_SCRUPLE;
        assert!(!is_high_fee(xsl / 200, xsl));
        assert!(is_high_fee(xsl / 100 + 1, 1_000 * xsl));
        assert!(!is_high_fee(xsl / 100, 1_000 * xsl));
        assert!(is_high_fee(51, 1_000));
        assert!(!is_high_fee(50, 1_000));
        assert!(is_high_fee(1, 0));
    }

    #[test]
    fn cumulative_histogram_does_not_overcount_total_bytes() {
        // 10 cumulative bins climbing from 10 KB to 100 KB total mempool.
        // A naive sum would produce 550 KB (>= 500 KB QUIET_MEMPOOL_BYTES) and break anchoring!
        let hist: Vec<FeeHistogramEntry> = (0..10)
            .map(|i| FeeHistogramEntry {
                fee_rate_per_byte: (100 - i * 10) as f64,
                bytes: ((i + 1) * 10_000) as u64,
            })
            .collect();
        let p = FeeRatePresets::from_electrum_signals(1, Some(90), Some(50), Some(10), &hist, 40);
        assert_eq!(p.mempool_bytes, 100_000);
        assert_eq!(p.min, 1);
        assert_eq!(p.normal, 2);
        assert_eq!(p.priority, 5);
    }

    #[test]
    fn cumulative_histogram_computes_exact_p50_p90_deltas() {
        // Total mempool = 1_000_000 B:
        // - rate 50: 100_000 B delta (cum 100_000) -> top 10%
        // - rate 10: 300_000 B delta (cum 400_000) -> 60%..90%
        // - rate 2:  600_000 B delta (cum 1_000_000) -> 0%..60%
        let hist = vec![
            FeeHistogramEntry {
                fee_rate_per_byte: 50.0,
                bytes: 100_000,
            },
            FeeHistogramEntry {
                fee_rate_per_byte: 10.0,
                bytes: 400_000,
            },
            FeeHistogramEntry {
                fee_rate_per_byte: 2.0,
                bytes: 1_000_000,
            },
        ];
        // Leave est_1 / est_3 None so presets use histogram p50 and p90 directly.
        // Ascending deltas: (2, 600k), (10, 300k), (50, 100k).
        // p50 (500k) -> rate 2; p90 (900k) -> rate 10.
        let p = FeeRatePresets::from_electrum_signals(1, None, None, Some(1), &hist, 500);
        assert_eq!(p.mempool_bytes, 1_000_000);
        assert_eq!(p.min, 1);
        assert_eq!(p.normal, 2);
        assert_eq!(p.priority, 10);
    }
}
