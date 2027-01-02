//! Bit-for-bit Bitcoin Cash `aserti3-2d` (ASERT) consensus Difficulty Adjustment Algorithm.
//!
//! Matches Bitcoin Cash Node (`src/pow.cpp` `CalculateASERT` / `GetNextASERTWorkRequired` and
//! `src/chainparams.cpp` `asertAnchorParams`) identically using pure integer arithmetic.
//!
//! Because ASERT is stateless given only the fixed anchor block tuple
//! `(anchor_height, anchor_bits, anchor_parent_time)` and the parent block's `(height, timestamp)`,
//! an SPV header chain anchored at any verified checkpoint `cp_height >= 661_647` can validate
//! exact consensus `nBits` for every subsequent block `cp_height + 1 ..= tip` without downloading
//! historical blocks `661_648 .. cp_height`.

use crate::error::{BchError, BchResult};
use crate::hd::BchNetwork;
use crate::u256::U256;

/// Mainnet `aserti3-2d` anchor block height (Nov 15, 2020 upgrade).
pub const MAINNET_ASERT_ANCHOR_HEIGHT: u64 = 661_647;

/// Mainnet `aserti3-2d` anchor block compact target (`nBits`).
pub const MAINNET_ASERT_ANCHOR_BITS: u32 = 0x1804_dafe;

/// Mainnet `aserti3-2d` anchor parent timestamp (Unix timestamp of block `661_646`).
pub const MAINNET_ASERT_ANCHOR_PARENT_TIME: u64 = 1_605_447_844;

/// Chipnet `aserti3-2d` anchor block height (BCHN `src/chainparams.cpp` chipnet).
pub const CHIPNET_ASERT_ANCHOR_HEIGHT: u64 = 16_844;

/// Chipnet `aserti3-2d` anchor block compact target (`nBits`).
pub const CHIPNET_ASERT_ANCHOR_BITS: u32 = POW_LIMIT_BITS;

/// Chipnet `aserti3-2d` anchor parent timestamp (Unix timestamp of chipnet block `16_843`).
pub const CHIPNET_ASERT_ANCHOR_PARENT_TIME: u64 = 1_605_451_779;

/// Mainnet ASERT half-life in seconds (2 days = `172_800`s).
pub const ASERT_HALF_LIFE: u64 = 172_800;

/// Chipnet / testnet ASERT half-life in seconds (1 hour = `3_600`s).
pub const CHIPNET_ASERT_HALF_LIFE: u64 = 3_600;

/// Ideal block spacing in seconds (10 minutes = `600`s).
pub const ASERT_IDEAL_SPACING: u64 = 600;

/// Difficulty-1 `powLimit` compact encoding (`0x1d00ffff`).
pub const POW_LIMIT_BITS: u32 = 0x1d00_ffff;

/// Difficulty-1 `powLimit` 256-bit big-endian target (`00000000ffff...ffff`).
pub const POW_LIMIT_BYTES_BE: [u8; 32] = [
    0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
    0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
];

/// Network consensus parameters for `aserti3-2d`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AsertParams {
    pub anchor_height: u64,
    pub anchor_bits: u32,
    pub anchor_parent_time: u64,
    pub half_life_secs: u64,
    pub target_spacing_secs: u64,
    pub pow_limit: U256,
    pub pow_limit_bits: u32,
    pub allow_min_difficulty_blocks: bool,
}

impl AsertParams {
    /// Verified Bitcoin Cash mainnet `aserti3-2d` consensus parameters.
    pub fn mainnet() -> Self {
        Self {
            anchor_height: MAINNET_ASERT_ANCHOR_HEIGHT,
            anchor_bits: MAINNET_ASERT_ANCHOR_BITS,
            anchor_parent_time: MAINNET_ASERT_ANCHOR_PARENT_TIME,
            half_life_secs: ASERT_HALF_LIFE,
            target_spacing_secs: ASERT_IDEAL_SPACING,
            pow_limit: U256::from_be_bytes(POW_LIMIT_BYTES_BE),
            pow_limit_bits: POW_LIMIT_BITS,
            allow_min_difficulty_blocks: false,
        }
    }

    /// Return default `aserti3-2d` parameters for `network`.
    pub fn for_network(network: BchNetwork) -> Self {
        match network {
            BchNetwork::Mainnet => Self::mainnet(),
            BchNetwork::Chipnet => Self {
                anchor_height: CHIPNET_ASERT_ANCHOR_HEIGHT,
                anchor_bits: CHIPNET_ASERT_ANCHOR_BITS,
                anchor_parent_time: CHIPNET_ASERT_ANCHOR_PARENT_TIME,
                half_life_secs: CHIPNET_ASERT_HALF_LIFE,
                target_spacing_secs: ASERT_IDEAL_SPACING,
                pow_limit: U256::from_be_bytes(POW_LIMIT_BYTES_BE),
                pow_limit_bits: POW_LIMIT_BITS,
                allow_min_difficulty_blocks: true,
            },
        }
    }
}

/// Compute the exact required compact `nBits` for the block at height `parent_height + 1`
/// under Bitcoin Cash `aserti3-2d` (matching BCHN `CalculateASERT` bit-for-bit).
pub fn next_bits_required(
    params: &AsertParams,
    parent_height: u64,
    parent_time: u64,
    block_time: u64,
) -> BchResult<u32> {
    if parent_height < params.anchor_height {
        return Err(BchError::InvalidTx(format!(
            "cannot apply ASERT below anchor height {} (parent={parent_height})",
            params.anchor_height
        )));
    }
    if params.half_life_secs == 0 {
        return Err(BchError::InvalidArgument(
            "ASERT half-life must be non-zero".into(),
        ));
    }

    // Testnet / Chipnet 20-minute minimum-difficulty exception (strictly OFF on mainnet).
    if params.allow_min_difficulty_blocks
        && block_time > parent_time.saturating_add(2 * params.target_spacing_secs)
    {
        return Ok(params.pow_limit_bits);
    }

    let ref_target = U256::from_compact(params.anchor_bits)
        .ok_or_else(|| BchError::InvalidArgument("invalid ASERT anchor nBits".into()))?;
    let pow_limit = params.pow_limit;

    // Step 1: Signed height and timestamp deltas in i128 (immune to adversarial overflow).
    let n_time_diff: i128 = i128::from(parent_time) - i128::from(params.anchor_parent_time);
    let n_height_diff: i128 = i128::from(parent_height) - i128::from(params.anchor_height);

    // Step 2: Fixed-point exponent with radix 2^16 = 65536.
    // Rust `i128 / i128` truncates toward zero, matching C++ signed `/` in BCHN `pow.cpp`.
    let numerator: i128 =
        (n_time_diff - i128::from(params.target_spacing_secs) * (n_height_diff + 1)) * 65_536;
    let exponent: i128 = numerator / i128::from(params.half_life_secs);

    // Step 3: Arithmetic right shift floors toward -infinity so `0 <= frac < 65_536` ALWAYS,
    // satisfying `exponent == shifts * 65_536 + frac` for both positive and negative exponents.
    let mut shifts: i128 = exponent >> 16;
    let frac: u128 = (exponent - (shifts << 16)) as u128;
    debug_assert!(frac < 65_536);

    // Step 4: Cubic polynomial approximation of `65536 * 2^(frac / 65536)`.
    let poly: u128 = 195_766_423_245_049u128 * frac
        + 971_821_376u128 * frac * frac
        + 5_127u128 * frac * frac * frac
        + (1u128 << 47);
    let factor: u32 = (65_536u128 + (poly >> 48)) as u32;

    // Step 5: Multiply `ref_target * factor` into 320-bit `[u64; 5]` (matching BCHN
    // `CalculateASERT` bit-for-bit for all mainnet/chipnet targets `<= 0x1d00ffff`, while also
    // avoiding 256-bit wrap on synthetic regtest-difficulty targets near `2^254`), then apply
    // signed `shifts -= 16`.
    let mut wide = [0u64; 5];
    let mut carry = 0u128;
    for i in 0..4 {
        let prod = u128::from(ref_target.0[i]) * u128::from(factor) + carry;
        wide[i] = prod as u64;
        carry = prod >> 64;
    }
    wide[4] = carry as u64;

    shifts -= 16;
    let mut next_target = if shifts <= 0 {
        let rshift = (-shifts) as u128;
        if rshift >= 320 {
            U256::ZERO
        } else {
            let word_shift = (rshift / 64) as usize;
            let bit_shift = (rshift % 64) as u32;
            let mut shifted = [0u64; 5];
            for (i, slot) in shifted.iter_mut().enumerate() {
                if i + word_shift < 5 {
                    let lo = wide[i + word_shift] >> bit_shift;
                    let hi = if bit_shift > 0 && i + word_shift + 1 < 5 {
                        wide[i + word_shift + 1] << (64 - bit_shift)
                    } else {
                        0
                    };
                    *slot = lo | hi;
                }
            }
            if shifted[4] != 0 {
                pow_limit
            } else {
                U256([shifted[0], shifted[1], shifted[2], shifted[3]])
            }
        }
    } else if wide[4] != 0 || shifts >= 256 {
        pow_limit
    } else {
        let base = U256([wide[0], wide[1], wide[2], wide[3]]);
        let lshift = shifts as u32;
        let shifted = base.shl(lshift);
        // Exact overflow check matching BCHN: `(nextTargetShifted >> shifts) != nextTarget`.
        if shifted.shr(lshift) != base {
            pow_limit
        } else {
            shifted
        }
    };

    // Step 6: Clamp to `[1, pow_limit]` and serialize to canonical Bitcoin compact `nBits`.
    if next_target.is_zero() {
        next_target = U256::ONE;
    } else if next_target > pow_limit {
        next_target = pow_limit;
    }
    Ok(next_target.to_compact())
}

/// Alias for [`next_bits_required`] matching BCHN's `CalculateASERT` nomenclature.
pub fn calculate_asert_bits(
    params: &AsertParams,
    parent_height: u64,
    parent_time: u64,
    block_time: u64,
) -> BchResult<u32> {
    next_bits_required(params, parent_height, parent_time, block_time)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asert_zero_delta_and_exact_half_life_doublings_and_halvings() {
        let params = AsertParams::mainnet();
        let ideal_parent_time = MAINNET_ASERT_ANCHOR_PARENT_TIME + ASERT_IDEAL_SPACING;

        // Zero time drift from schedule -> exact anchor nBits.
        assert_eq!(
            next_bits_required(&params, MAINNET_ASERT_ANCHOR_HEIGHT, ideal_parent_time, ideal_parent_time + 600)
                .unwrap(),
            MAINNET_ASERT_ANCHOR_BITS
        );

        // +1 half-life (+172,800s) -> target doubles (`0x1804dafe * 2 == 0x1809b5fc`).
        assert_eq!(
            next_bits_required(
                &params,
                MAINNET_ASERT_ANCHOR_HEIGHT,
                ideal_parent_time + ASERT_HALF_LIFE,
                ideal_parent_time + ASERT_HALF_LIFE + 600,
            )
            .unwrap(),
            0x1809_b5fc
        );

        // -1 half-life (-172,800s) -> target halves (`0x1804dafe / 2 == 0x18026d7f`).
        assert_eq!(
            next_bits_required(
                &params,
                MAINNET_ASERT_ANCHOR_HEIGHT,
                ideal_parent_time - ASERT_HALF_LIFE,
                ideal_parent_time - ASERT_HALF_LIFE + 600,
            )
            .unwrap(),
            0x1802_6d7f
        );
    }

    #[test]
    fn asert_exact_fractional_positive_and_negative_vectors_and_clamps() {
        let params = AsertParams::mainnet();
        let parent_h = MAINNET_ASERT_ANCHOR_HEIGHT + 100;
        let ideal_pt = MAINNET_ASERT_ANCHOR_PARENT_TIME + 101 * ASERT_IDEAL_SPACING;

        let vectors: &[(i64, u32)] = &[
            (-86_400, 0x1803_6eda),
            (-1_200, 0x1804_d50b),
            (-600, 0x1804_d806),
            (-300, 0x1804_d983),
            (-1, 0x1804_dafe),
            (0, 0x1804_dafe),
            (1, 0x1804_dafe),
            (300, 0x1804_dc7d),
            (600, 0x1804_ddfd),
            (1_200, 0x1804_e101),
            (86_400, 0x1806_ddb4),
            (10_000_000, POW_LIMIT_BITS),
        ];

        for &(delta, expected_bits) in vectors {
            let pt = (ideal_pt as i128 + i128::from(delta)) as u64;
            let got = next_bits_required(&params, parent_h, pt, pt + 600).unwrap();
            assert_eq!(
                got, expected_bits,
                "ASERT mismatch for delta={delta}: got 0x{got:08x}, expected 0x{expected_bits:08x}"
            );
        }

        // Extreme negative drift (rshift >= 256) clamps cleanly to minimum target `1` (`0x0101_0000`).
        let extreme_early_h = MAINNET_ASERT_ANCHOR_HEIGHT + 100_000;
        let extreme_early_bits = next_bits_required(
            &params,
            extreme_early_h,
            MAINNET_ASERT_ANCHOR_PARENT_TIME + 600,
            MAINNET_ASERT_ANCHOR_PARENT_TIME + 1_200,
        )
        .unwrap();
        assert_eq!(extreme_early_bits, 0x0101_0000);

        // Below anchor height must fail closed.
        assert!(next_bits_required(&params, MAINNET_ASERT_ANCHOR_HEIGHT - 1, ideal_pt, ideal_pt + 600).is_err());
    }

    #[test]
    fn asert_matches_mainnet_cashtokens_activation_block_792772() {
        let params = AsertParams::mainnet();
        // Genuine BCH mainnet block 792,772 (`BCH_CHECKPOINT_RAW_HEADER_HEX`) carries nBits
        // `0x1805842c`, 131,125 blocks after the Nov 2020 anchor (661,647).
        let got = next_bits_required(&params, 792_771, 1_684_154_638, 1_684_157_063).unwrap();
        assert_eq!(got, 0x1805_842c);
    }

    #[test]
    fn chipnet_min_difficulty_rule_activates_only_after_20_minutes() {
        let mut chipnet = AsertParams::for_network(BchNetwork::Chipnet);
        chipnet.anchor_bits = 0x1c00_ffff;
        let parent_h = chipnet.anchor_height + 10;
        let pt = chipnet.anchor_parent_time + 11 * ASERT_IDEAL_SPACING;
        let normal = next_bits_required(&chipnet, parent_h, pt, pt + 1_200).unwrap();
        let min_diff = next_bits_required(&chipnet, parent_h, pt, pt + 1_201).unwrap();
        assert_eq!(normal, 0x1c00_ffff);
        assert_eq!(min_diff, POW_LIMIT_BITS);
    }

    #[test]
    fn chipnet_uses_canonical_bchn_asert_anchor_params() {
        let chipnet = AsertParams::for_network(BchNetwork::Chipnet);
        assert_eq!(chipnet.anchor_height, 16_844);
        assert_eq!(chipnet.anchor_bits, 0x1d00_ffff);
        assert_eq!(chipnet.anchor_parent_time, 1_605_451_779);
        assert_eq!(chipnet.half_life_secs, 3_600);
        assert_eq!(chipnet.target_spacing_secs, 600);
        assert!(chipnet.allow_min_difficulty_blocks);

        // Zero drift from the canonical Chipnet anchor schedule keeps anchor nBits (`0x1d00ffff`),
        // while a block 1 Chipnet half-life (3,600s) ahead of schedule tightens target strictly below powLimit.
        let ideal_parent_time = CHIPNET_ASERT_ANCHOR_PARENT_TIME + ASERT_IDEAL_SPACING;
        let on_schedule = next_bits_required(
            &chipnet,
            CHIPNET_ASERT_ANCHOR_HEIGHT,
            ideal_parent_time,
            ideal_parent_time + 600,
        )
        .unwrap();
        assert_eq!(on_schedule, POW_LIMIT_BITS);

        let fast_bits = next_bits_required(
            &chipnet,
            CHIPNET_ASERT_ANCHOR_HEIGHT,
            ideal_parent_time - CHIPNET_ASERT_HALF_LIFE,
            ideal_parent_time - CHIPNET_ASERT_HALF_LIFE + 600,
        )
        .unwrap();
        assert!(
            U256::from_compact(fast_bits).unwrap() < U256::from_compact(POW_LIMIT_BITS).unwrap(),
            "faster Chipnet block must tighten target below powLimit: 0x{fast_bits:08x}"
        );

        // Verify exact 1-hour Chipnet half-life doubling/halving against anchor_parent_time 1_605_451_779.
        let mut stricter_chipnet = chipnet;
        stricter_chipnet.anchor_bits = 0x1804_dafe;
        assert_eq!(
            next_bits_required(
                &stricter_chipnet,
                CHIPNET_ASERT_ANCHOR_HEIGHT,
                ideal_parent_time + CHIPNET_ASERT_HALF_LIFE,
                ideal_parent_time + CHIPNET_ASERT_HALF_LIFE + 600,
            )
            .unwrap(),
            0x1809_b5fc
        );
        assert_eq!(
            next_bits_required(
                &stricter_chipnet,
                CHIPNET_ASERT_ANCHOR_HEIGHT,
                ideal_parent_time - CHIPNET_ASERT_HALF_LIFE,
                ideal_parent_time - CHIPNET_ASERT_HALF_LIFE + 600,
            )
            .unwrap(),
            0x1802_6d7f
        );
    }
}
