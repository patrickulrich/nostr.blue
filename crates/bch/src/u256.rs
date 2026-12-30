//! Pure-Rust 256-bit unsigned integer (`U256`) matching Bitcoin Core / BCHN `arith_uint256`
//! compact target (`nBits`) encoding, shift semantics, and cumulative PoW chainwork math.
//!
//! Zero external bigint crates required.

use std::cmp::Ordering;

/// Little-endian 256-bit unsigned integer (`limbs[0]` = least significant 64 bits).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub struct U256(pub [u64; 4]);

impl U256 {
    pub const ZERO: Self = Self([0, 0, 0, 0]);
    pub const ONE: Self = Self([1, 0, 0, 0]);
    pub const MAX: Self = Self([u64::MAX, u64::MAX, u64::MAX, u64::MAX]);

    pub const fn from_u64(v: u64) -> Self {
        Self([v, 0, 0, 0])
    }

    pub const fn low_u32(self) -> u32 {
        self.0[0] as u32
    }

    pub const fn is_zero(self) -> bool {
        (self.0[0] | self.0[1] | self.0[2] | self.0[3]) == 0
    }

    pub fn from_be_bytes(bytes: [u8; 32]) -> Self {
        Self([
            u64::from_be_bytes([
                bytes[24], bytes[25], bytes[26], bytes[27], bytes[28], bytes[29], bytes[30],
                bytes[31],
            ]),
            u64::from_be_bytes([
                bytes[16], bytes[17], bytes[18], bytes[19], bytes[20], bytes[21], bytes[22],
                bytes[23],
            ]),
            u64::from_be_bytes([
                bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14],
                bytes[15],
            ]),
            u64::from_be_bytes([
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
            ]),
        ])
    }

    pub fn to_be_bytes(self) -> [u8; 32] {
        let mut out = [0u8; 32];
        out[0..8].copy_from_slice(&self.0[3].to_be_bytes());
        out[8..16].copy_from_slice(&self.0[2].to_be_bytes());
        out[16..24].copy_from_slice(&self.0[1].to_be_bytes());
        out[24..32].copy_from_slice(&self.0[0].to_be_bytes());
        out
    }

    pub fn from_le_bytes(bytes: [u8; 32]) -> Self {
        Self([
            u64::from_le_bytes([
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
            ]),
            u64::from_le_bytes([
                bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14],
                bytes[15],
            ]),
            u64::from_le_bytes([
                bytes[16], bytes[17], bytes[18], bytes[19], bytes[20], bytes[21], bytes[22],
                bytes[23],
            ]),
            u64::from_le_bytes([
                bytes[24], bytes[25], bytes[26], bytes[27], bytes[28], bytes[29], bytes[30],
                bytes[31],
            ]),
        ])
    }

    pub fn to_le_bytes(self) -> [u8; 32] {
        let mut out = [0u8; 32];
        out[0..8].copy_from_slice(&self.0[0].to_le_bytes());
        out[8..16].copy_from_slice(&self.0[1].to_le_bytes());
        out[16..24].copy_from_slice(&self.0[2].to_le_bytes());
        out[24..32].copy_from_slice(&self.0[3].to_le_bytes());
        out
    }

    /// Number of significant bits (`0` for `U256::ZERO`, `1..=256` otherwise).
    pub const fn bit_len(self) -> u32 {
        if self.0[3] != 0 {
            192 + (64 - self.0[3].leading_zeros())
        } else if self.0[2] != 0 {
            128 + (64 - self.0[2].leading_zeros())
        } else if self.0[1] != 0 {
            64 + (64 - self.0[1].leading_zeros())
        } else {
            64 - self.0[0].leading_zeros()
        }
    }

    #[inline]
    const fn bit(self, idx: u32) -> bool {
        if idx >= 256 {
            return false;
        }
        let word = (idx / 64) as usize;
        let offset = idx % 64;
        ((self.0[word] >> offset) & 1) != 0
    }

    #[inline]
    fn set_bit(&mut self, idx: u32) {
        if idx < 256 {
            let word = (idx / 64) as usize;
            let offset = idx % 64;
            self.0[word] |= 1u64 << offset;
        }
    }

    pub const fn bitnot(self) -> Self {
        Self([!self.0[0], !self.0[1], !self.0[2], !self.0[3]])
    }

    pub fn overflowing_add(self, rhs: Self) -> (Self, bool) {
        let mut out = [0u64; 4];
        let mut carry = 0u128;
        for i in 0..4 {
            let sum = u128::from(self.0[i]) + u128::from(rhs.0[i]) + carry;
            out[i] = sum as u64;
            carry = sum >> 64;
        }
        (Self(out), carry != 0)
    }

    pub fn checked_add(self, rhs: Self) -> Option<Self> {
        let (val, overflow) = self.overflowing_add(rhs);
        (!overflow).then_some(val)
    }

    pub fn saturating_add(self, rhs: Self) -> Self {
        let (val, overflow) = self.overflowing_add(rhs);
        if overflow {
            Self::MAX
        } else {
            val
        }
    }

    pub fn wrapping_add(self, rhs: Self) -> Self {
        self.overflowing_add(rhs).0
    }

    pub fn overflowing_sub(self, rhs: Self) -> (Self, bool) {
        let mut out = [0u64; 4];
        let mut borrow = 0u128;
        for i in 0..4 {
            let a = u128::from(self.0[i]);
            let b = u128::from(rhs.0[i]) + borrow;
            if a >= b {
                out[i] = (a - b) as u64;
                borrow = 0;
            } else {
                out[i] = ((1u128 << 64) + a - b) as u64;
                borrow = 1;
            }
        }
        (Self(out), borrow != 0)
    }

    pub fn checked_sub(self, rhs: Self) -> Option<Self> {
        let (val, underflow) = self.overflowing_sub(rhs);
        (!underflow).then_some(val)
    }

    pub fn saturating_sub(self, rhs: Self) -> Self {
        let (val, underflow) = self.overflowing_sub(rhs);
        if underflow {
            Self::ZERO
        } else {
            val
        }
    }

    pub fn wrapping_sub(self, rhs: Self) -> Self {
        self.overflowing_sub(rhs).0
    }

    /// Wrapping left shift matching BCHN `arith_uint256::operator<<=`.
    #[allow(clippy::should_implement_trait)]
    pub fn shl(self, shift: u32) -> Self {
        if shift >= 256 {
            return Self::ZERO;
        }
        let word_shift = (shift / 64) as usize;
        let bit_shift = shift % 64;
        let mut out = [0u64; 4];
        if bit_shift == 0 {
            for (i, slot) in out.iter_mut().enumerate().skip(word_shift) {
                *slot = self.0[i - word_shift];
            }
        } else {
            for (i, slot) in out.iter_mut().enumerate().skip(word_shift) {
                let lo = self.0[i - word_shift] << bit_shift;
                let hi = if i > word_shift {
                    self.0[i - word_shift - 1] >> (64 - bit_shift)
                } else {
                    0
                };
                *slot = lo | hi;
            }
        }
        Self(out)
    }

    /// Logical right shift matching BCHN `arith_uint256::operator>>=`.
    #[allow(clippy::should_implement_trait)]
    pub fn shr(self, shift: u32) -> Self {
        if shift >= 256 {
            return Self::ZERO;
        }
        let word_shift = (shift / 64) as usize;
        let bit_shift = shift % 64;
        let mut out = [0u64; 4];
        let limit = 4 - word_shift;
        if bit_shift == 0 {
            for (i, slot) in out.iter_mut().enumerate().take(limit) {
                *slot = self.0[i + word_shift];
            }
        } else {
            for (i, slot) in out.iter_mut().enumerate().take(limit) {
                let lo = self.0[i + word_shift] >> bit_shift;
                let hi = if i + word_shift + 1 < 4 {
                    self.0[i + word_shift + 1] << (64 - bit_shift)
                } else {
                    0
                };
                *slot = lo | hi;
            }
        }
        Self(out)
    }

    /// Multiply by a `u32` (wrapping mod `2^256`, matching BCHN `arith_uint256::operator*=`).
    pub fn mul_u32(self, rhs: u32) -> Self {
        let m = u128::from(rhs);
        let mut out = [0u64; 4];
        let mut carry = 0u128;
        for i in 0..4 {
            let prod = u128::from(self.0[i]) * m + carry;
            out[i] = prod as u64;
            carry = prod >> 64;
        }
        Self(out)
    }

    /// Exact unsigned integer division `(quotient, remainder)`. Returns `None` if `divisor == 0`.
    pub fn div_rem(self, divisor: Self) -> Option<(Self, Self)> {
        if divisor.is_zero() {
            return None;
        }
        if self < divisor {
            return Some((Self::ZERO, self));
        }
        let mut quotient = Self::ZERO;
        let mut remainder = Self::ZERO;
        let bits = self.bit_len();
        for bit_idx in (0..bits).rev() {
            let carry = (remainder.0[3] >> 63) != 0;
            remainder = remainder.shl(1);
            if self.bit(bit_idx) {
                remainder.0[0] |= 1;
            }
            if carry || remainder >= divisor {
                remainder = remainder.wrapping_sub(divisor);
                quotient.set_bit(bit_idx);
            }
        }
        Some((quotient, remainder))
    }

    /// Decode canonical positive Bitcoin compact `nBits` matching BCHN `arith_uint256::SetCompact`.
    ///
    /// Returns `None` if the target is zero, negative (sign bit `0x0080_0000` set), or overflows
    /// 256 bits.
    pub fn from_compact(bits: u32) -> Option<Self> {
        let size = (bits >> 24) as usize;
        let word = bits & 0x007f_ffff;
        if word == 0 || (bits & 0x0080_0000) != 0 {
            return None;
        }
        let val = if size <= 3 {
            let shifted = word >> (8 * (3 - size));
            if shifted == 0 {
                return None;
            }
            Self::from_u64(u64::from(shifted))
        } else {
            let overflow = size > 34
                || (size == 34 && word > 0xff)
                || (size == 33 && word > 0xffff);
            if overflow {
                return None;
            }
            Self::from_u64(u64::from(word)).shl(8 * (size as u32 - 3))
        };
        Some(val)
    }

    /// Encode into canonical Bitcoin compact `nBits` matching BCHN `arith_uint256::GetCompact(false)`.
    pub fn to_compact(self) -> u32 {
        if self.is_zero() {
            return 0;
        }
        let mut size = self.bit_len().div_ceil(8);
        let mut compact = if size <= 3 {
            self.low_u32() << (8 * (3 - size))
        } else {
            self.shr(8 * (size - 3)).low_u32()
        };
        // Sign-bit normalization: bit 23 denotes negative in compact format.
        if (compact & 0x0080_0000) != 0 {
            compact >>= 8;
            size += 1;
        }
        (compact & 0x007f_ffff) | (size << 24)
    }

    /// Exact Bitcoin PoW block work matching BCHN `GetBlockProof`:
    /// `floor(2^256 / (target + 1)) == (~target / (target + 1)) + 1`.
    pub fn work_from_target(target: Self) -> Option<Self> {
        if target.is_zero() {
            return None;
        }
        if target == Self::MAX {
            return Some(Self::ONE);
        }
        let denom = target.checked_add(Self::ONE)?;
        let (q, _) = target.bitnot().div_rem(denom)?;
        Some(q.saturating_add(Self::ONE))
    }

    /// Compute exact PoW block work directly from a valid positive compact `nBits`.
    pub fn work_from_compact_bits(bits: u32) -> Option<Self> {
        let target = Self::from_compact(bits)?;
        Self::work_from_target(target)
    }
}

impl Ord for U256 {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0[3]
            .cmp(&other.0[3])
            .then_with(|| self.0[2].cmp(&other.0[2]))
            .then_with(|| self.0[1].cmp(&other.0[1]))
            .then_with(|| self.0[0].cmp(&other.0[0]))
    }
}

impl PartialOrd for U256 {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_bits_roundtrip_and_sign_bit_normalization() {
        // Difficulty-1 powLimit (`0x1d00ffff`)
        let pow_limit = U256::from_compact(0x1d00_ffff).unwrap();
        assert_eq!(pow_limit.to_compact(), 0x1d00_ffff);

        // ASERT anchor (`0x1804dafe`) & block 792,772 (`0x1805842c`)
        assert_eq!(
            U256::from_compact(0x1804_dafe).unwrap().to_compact(),
            0x1804_dafe
        );
        assert_eq!(
            U256::from_compact(0x1805_842c).unwrap().to_compact(),
            0x1805_842c
        );

        // Sign-bit normalization: `0x0080_0000` must shift right by 8 and increment exponent.
        let sign_edge = U256::from_u64(0x0080_0000);
        assert_eq!(sign_edge.to_compact(), 0x0400_8000);
        assert_eq!(U256::from_compact(0x0400_8000).unwrap(), sign_edge);

        // Minimum positive target `1` -> `0x0101_0000`
        assert_eq!(U256::ONE.to_compact(), 0x0101_0000);
        assert_eq!(U256::from_compact(0x0101_0000).unwrap(), U256::ONE);

        // U256::MAX compact encoding (`0x2100ffff`) roundtrips cleanly without overflow.
        let max_bits = U256::MAX.to_compact();
        assert_eq!(max_bits, 0x2100_ffff);
        assert!(U256::from_compact(max_bits).is_some());

        // Reject negative, zero, and overflowing compact encodings.
        assert!(U256::from_compact(0).is_none());
        assert!(U256::from_compact(0x1880_0001).is_none());
        assert!(U256::from_compact(0x2300_0001).is_none());
        assert!(U256::from_compact(0x2200_0100).is_none());
        assert!(U256::from_compact(0x2101_0000).is_none());
    }

    #[test]
    fn shifts_add_sub_mul_and_div_rem_edge_cases() {
        let a = U256::from_u64(0xdead_beef_cafe_babe);
        let shifted = a.shl(129);
        assert_eq!(shifted.shr(129), a);
        assert_eq!(a.shl(256), U256::ZERO);
        assert_eq!(a.shr(256), U256::ZERO);

        let (sum, ovf) = U256::MAX.overflowing_add(U256::ONE);
        assert!(ovf);
        assert_eq!(sum, U256::ZERO);
        assert_eq!(U256::ZERO.wrapping_sub(U256::ONE), U256::MAX);

        // Division with large divisor >= 2^255 (exercises remainder carry path).
        let big_div = U256([5, 0, 0, 1u64 << 63]);
        let (q, r) = U256::MAX.div_rem(big_div).unwrap();
        assert_eq!(q, U256::ONE);
        assert_eq!(r, U256::MAX.checked_sub(big_div).unwrap());
    }

    #[test]
    fn work_from_compact_bits_matches_bchn_get_block_proof() {
        // Difficulty-1 (`0x1d00ffff`): work = 0x100010001
        let w_pow = U256::work_from_compact_bits(0x1d00_ffff).unwrap();
        assert_eq!(
            hex::encode(w_pow.to_be_bytes()),
            "0000000000000000000000000000000000000000000000000000000100010001"
        );

        // Mainnet ASERT anchor (`0x1804dafe`)
        let w_anchor = U256::work_from_compact_bits(0x1804_dafe).unwrap();
        assert_eq!(
            hex::encode(w_anchor.to_be_bytes()),
            "000000000000000000000000000000000000000000000034b9715de42433f55f"
        );

        // Mainnet block 792,772 (`0x1805842c`)
        let w_792772 = U256::work_from_compact_bits(0x1805_842c).unwrap();
        assert_eq!(
            hex::encode(w_792772.to_be_bytes()),
            "00000000000000000000000000000000000000000000002e686f5448120f6453"
        );

        // Harder target (smaller value) strictly yields more work.
        assert!(w_anchor > w_792772);
        assert!(w_792772 > w_pow);
    }
}
