//! Pure-Rust Bitcoin Cash May 15, 2019 (`2019-05-15-schnorr`) 64/65-byte Schnorr signatures.
//!
//! **Zero new Cargo crates**: reuses `bitcoin::secp256k1` (`0.29`, constant-time `libsecp256k1`
//! scalar/point ops) + `bitcoin::hashes::{hmac, sha256}` alongside a constant-time `F_p` addition
//! chain (`libsecp256k1` `fe_sqrt`: 254 squarings + 13 multiplications) to evaluate exact
//! `jacobi(y(R), p) == +1`.
//!
//! Strictly implements the Bitcoin Cash 2019-05-15 specification (distinct from BIP-340):
//! - Challenge hash: single untagged `e = SHA256(B_r || B_P || m) mod n` where `B_P` is ALWAYS
//!   the 33-byte compressed encoding of public key `P` (even if `scriptSig` pushes 65B uncompressed).
//! - Nonce canonicalization: `jacobi(y(R), p) == +1` (quadratic residue mod `p`), NOT even Y!
//! - Deterministic nonce: RFC 6979 HMAC-SHA256 with exact 16-byte additional algorithm data
//!   `algo16 = b"Schnorr+SHA256  "` (two trailing ASCII spaces).
//! - Mandatory post-sign local self-verification before returning signature bytes.

use bitcoin::hashes::hmac::{Hmac, HmacEngine};
use bitcoin::hashes::{sha256, Hash, HashEngine};
use bitcoin::secp256k1::{PublicKey, Scalar, SecretKey};
use zeroize::Zeroizing;

use crate::error::{BchError, BchResult};
use crate::hd::secp_context;

/// Exact 16-byte RFC 6979 algorithm domain separator for BCH 2019-05-15 Schnorr (2 trailing spaces).
pub const BCH_SCHNORR_RFC6979_ALGO16: &[u8; 16] = b"Schnorr+SHA256  ";

/// secp256k1 field prime `p = 2^256 - 2^32 - 977` (big-endian).
const SECP256K1_P_BE: [u8; 32] = [
    0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
    0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xfe, 0xff, 0xff, 0xfc, 0x2f,
];

/// secp256k1 field prime `p` in little-endian `[u64; 4]` limbs.
const SECP256K1_P_LIMBS: [u64; 4] = [
    0xffff_fffe_ffff_fc2f,
    0xffff_ffff_ffff_ffff,
    0xffff_ffff_ffff_ffff,
    0xffff_ffff_ffff_ffff,
];

/// `2^256 mod p = 2^32 + 977` for fast constant-time Solinas folding.
const SECP256K1_FOLD_C: u128 = 0x0000_0001_0000_03d1;

/// secp256k1 group order `n` (big-endian).
const SECP256K1_N_BE: [u8; 32] = [
    0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xfe,
    0xba, 0xae, 0xdc, 0xe6, 0xaf, 0x48, 0xa0, 0x3b, 0xbf, 0xd2, 0x5e, 0x8c, 0xd0, 0x36, 0x41, 0x41,
];

/// Constant-time `F_p` field element represented in canonical `[0, p - 1]` little-endian `[u64; 4]`.
#[derive(Clone, Copy)]
struct Fp([u64; 4]);

impl Fp {
    /// Decode big-endian bytes into a non-zero canonical `F_p` element.
    /// Explicitly rejects `y == 0` and `y >= p`.
    fn from_be_nonzero_checked(be: &[u8; 32]) -> Option<Self> {
        if *be == [0u8; 32] || *be >= SECP256K1_P_BE {
            return None;
        }
        Some(Self([
            u64::from_be_bytes([be[24], be[25], be[26], be[27], be[28], be[29], be[30], be[31]]),
            u64::from_be_bytes([be[16], be[17], be[18], be[19], be[20], be[21], be[22], be[23]]),
            u64::from_be_bytes([be[8], be[9], be[10], be[11], be[12], be[13], be[14], be[15]]),
            u64::from_be_bytes([be[0], be[1], be[2], be[3], be[4], be[5], be[6], be[7]]),
        ]))
    }

    #[inline]
    fn ct_eq(self, other: Self) -> bool {
        let diff = (self.0[0] ^ other.0[0])
            | (self.0[1] ^ other.0[1])
            | (self.0[2] ^ other.0[2])
            | (self.0[3] ^ other.0[3]);
        diff == 0
    }

    /// Constant-time conditional subtraction of `p` (`limbs < 2^256` -> `[0, p - 1]`).
    #[inline]
    fn reduce_once(limbs: [u64; 4]) -> Self {
        let (d0, b0) = limbs[0].overflowing_sub(SECP256K1_P_LIMBS[0]);
        let (d1, b1a) = limbs[1].overflowing_sub(SECP256K1_P_LIMBS[1]);
        let (d1, b1b) = d1.overflowing_sub(u64::from(b0));
        let b1 = b1a | b1b;
        let (d2, b2a) = limbs[2].overflowing_sub(SECP256K1_P_LIMBS[2]);
        let (d2, b2b) = d2.overflowing_sub(u64::from(b1));
        let b2 = b2a | b2b;
        let (d3, b3a) = limbs[3].overflowing_sub(SECP256K1_P_LIMBS[3]);
        let (d3, b3b) = d3.overflowing_sub(u64::from(b2));
        let borrow = u64::from(b3a | b3b);

        // `mask = u64::MAX` when `limbs < p` (keep `limbs`); `mask = 0` when `limbs >= p` (use `d`).
        let mask = 0u64.wrapping_sub(borrow);
        let inv_mask = !mask;
        Self([
            (d0 & inv_mask) | (limbs[0] & mask),
            (d1 & inv_mask) | (limbs[1] & mask),
            (d2 & inv_mask) | (limbs[2] & mask),
            (d3 & inv_mask) | (limbs[3] & mask),
        ])
    }

    /// Constant-time modular multiplication in `F_p` using schoolbook `[u64; 8]` product +
    /// 3-pass Solinas reduction (`2^256 ≡ 2^32 + 977 mod p`) + branchless conditional subtraction.
    fn mul(self, rhs: Self) -> Self {
        let mut t = [0u64; 8];
        for i in 0..4 {
            let ai = u128::from(self.0[i]);
            let mut carry = 0u128;
            for j in 0..4 {
                let prod = ai * u128::from(rhs.0[j]) + u128::from(t[i + j]) + carry;
                t[i + j] = prod as u64;
                carry = prod >> 64;
            }
            t[i + 4] = carry as u64;
        }

        // Pass 1: fold high 256 bits `t[4..8] * C` into low 256 bits `t[0..4]`.
        let mut r = [0u64; 4];
        let mut carry = 0u128;
        for i in 0..4 {
            let acc = u128::from(t[i]) + u128::from(t[i + 4]) * SECP256K1_FOLD_C + carry;
            r[i] = acc as u64;
            carry = acc >> 64;
        }

        // Pass 2: fold `carry * C` (`carry <= 2^32 + 977`, so `fold2 < 2^66`).
        let fold2 = carry * SECP256K1_FOLD_C;
        let acc0 = u128::from(r[0]) + (fold2 & u128::from(u64::MAX));
        r[0] = acc0 as u64;
        let acc1 = u128::from(r[1]) + (fold2 >> 64) + (acc0 >> 64);
        r[1] = acc1 as u64;
        let acc2 = u128::from(r[2]) + (acc1 >> 64);
        r[2] = acc2 as u64;
        let acc3 = u128::from(r[3]) + (acc2 >> 64);
        r[3] = acc3 as u64;
        let c4 = acc3 >> 64; // strictly 0 or 1

        // Pass 3: fold `c4 * C` (guaranteed zero carry out of `r[3]`).
        let p0 = u128::from(r[0]) + c4 * SECP256K1_FOLD_C;
        r[0] = p0 as u64;
        let p1 = u128::from(r[1]) + (p0 >> 64);
        r[1] = p1 as u64;
        let p2 = u128::from(r[2]) + (p1 >> 64);
        r[2] = p2 as u64;
        let p3 = u128::from(r[3]) + (p2 >> 64);
        r[3] = p3 as u64;

        Self::reduce_once(r)
    }

    #[inline]
    fn sqr(self) -> Self {
        self.mul(self)
    }

    #[inline]
    fn sqr_n(mut self, n: usize) -> Self {
        for _ in 0..n {
            self = self.sqr();
        }
        self
    }
}

/// Constant-time exact Legendre/Jacobi quadratic-residue test `jacobi(y, p) == +1` over secp256k1's
/// prime field `F_p` (`p = 2^256 - 2^32 - 977 ≡ 3 mod 4`).
///
/// Uses `libsecp256k1`'s `fe_sqrt` addition chain (254 squarings + 13 multiplications total) to
/// compute `r = y^((p+1)/4) mod p` and check `r^2 == y mod p`, explicitly rejecting `y == 0` and
/// `y >= p` before running the chain.
pub(crate) fn fp_is_quadratic_residue(y_be: &[u8; 32]) -> bool {
    let Some(a) = Fp::from_be_nonzero_checked(y_be) else {
        return false;
    };

    // Addition chain for blocks of 1s in `(p + 1) / 4 = 2^254 - 2^30 - 244`: {2, 22, 223}.
    let x2 = a.sqr().mul(a);
    let x3 = x2.sqr().mul(a);
    let x6 = x3.sqr_n(3).mul(x3);
    let x9 = x6.sqr_n(3).mul(x3);
    let x11 = x9.sqr_n(2).mul(x2);
    let x22 = x11.sqr_n(11).mul(x11);
    let x44 = x22.sqr_n(22).mul(x22);
    let x88 = x44.sqr_n(44).mul(x44);
    let x176 = x88.sqr_n(88).mul(x88);
    let x220 = x176.sqr_n(44).mul(x44);
    let x223 = x220.sqr_n(3).mul(x3);

    let t1 = x223.sqr_n(23).mul(x22).sqr_n(6).mul(x2);
    let r = t1.sqr_n(2);
    let check = r.sqr();
    check.ct_eq(a)
}

/// Reduce an arbitrary 32-byte big-endian unsigned integer modulo secp256k1 order `n`
/// (since `2^256 - 1 < 2 * n`, at most one subtraction of `n` suffices).
fn reduce_be_mod_n(bytes: &[u8; 32]) -> [u8; 32] {
    if *bytes < SECP256K1_N_BE {
        return *bytes;
    }
    let mut out = [0u8; 32];
    let mut borrow = 0u16;
    for i in (0..32).rev() {
        let a = u16::from(bytes[i]);
        let b = u16::from(SECP256K1_N_BE[i]) + borrow;
        if a >= b {
            out[i] = (a - b) as u8;
            borrow = 0;
        } else {
            out[i] = (256 + a - b) as u8;
            borrow = 1;
        }
    }
    out
}

fn hmac_sha256_parts(key: &[u8; 32], parts: &[&[u8]]) -> [u8; 32] {
    let mut engine = HmacEngine::<sha256::Hash>::new(key);
    for part in parts {
        engine.input(part);
    }
    Hmac::<sha256::Hash>::from_engine(engine).to_byte_array()
}

/// RFC 6979 HMAC-SHA256 deterministic DRBG matching `libsecp256k1`'s `nonce_function_rfc6979`
/// with `data = NULL` and `algo16 = b"Schnorr+SHA256  "`.
struct Rfc6979BchDrbg {
    k: Zeroizing<[u8; 32]>,
    v: Zeroizing<[u8; 32]>,
    retry: bool,
}

impl Rfc6979BchDrbg {
    fn new(seckey: &[u8; 32], msg32: &[u8; 32]) -> Self {
        let h1 = reduce_be_mod_n(msg32);
        let mut keydata = Zeroizing::new([0u8; 80]);
        keydata[0..32].copy_from_slice(seckey);
        keydata[32..64].copy_from_slice(&h1);
        keydata[64..80].copy_from_slice(BCH_SCHNORR_RFC6979_ALGO16);

        let mut v = Zeroizing::new([0x01u8; 32]);
        let mut k = Zeroizing::new([0x00u8; 32]);

        // RFC 6979 §3.2.d & §3.2.e
        *k = hmac_sha256_parts(&k, &[&*v, &[0x00], &*keydata]);
        *v = hmac_sha256_parts(&k, &[&*v]);
        // RFC 6979 §3.2.f & §3.2.g
        *k = hmac_sha256_parts(&k, &[&*v, &[0x01], &*keydata]);
        *v = hmac_sha256_parts(&k, &[&*v]);

        Self { k, v, retry: false }
    }

    /// Generate the next candidate 32-byte nonce strictly in `[1, n - 1]`.
    fn next_valid_nonce(&mut self) -> Zeroizing<[u8; 32]> {
        loop {
            if self.retry {
                *self.k = hmac_sha256_parts(&self.k, &[&*self.v, &[0x00]]);
                *self.v = hmac_sha256_parts(&self.k, &[&*self.v]);
            }
            *self.v = hmac_sha256_parts(&self.k, &[&*self.v]);
            self.retry = true;

            if *self.v != [0u8; 32] && *self.v < SECP256K1_N_BE {
                return Zeroizing::new(*self.v);
            }
        }
    }
}

/// Deterministic first RFC 6979 nonce for BCH 2019-05-15 Schnorr (exposed for unit tests).
#[cfg(test)]
pub(crate) fn rfc6979_generate_k_bch_schnorr(
    seckey: &[u8; 32],
    msg32: &[u8; 32],
) -> Zeroizing<[u8; 32]> {
    let mut drbg = Rfc6979BchDrbg::new(seckey, msg32);
    drbg.next_valid_nonce()
}

/// Compute BCH 2019-05-15 challenge scalar `e = SHA256(B_r || B_P || msg32) mod n`
/// where `B_r` is 32 bytes, `B_P` is ALWAYS 33-byte compressed pubkey, and `msg32` is 32 bytes.
fn compute_bch_schnorr_challenge(
    r_x: &[u8; 32],
    compressed_pubkey: &[u8; 33],
    msg32: &[u8; 32],
) -> [u8; 32] {
    let mut engine = sha256::Hash::engine();
    engine.input(r_x);
    engine.input(compressed_pubkey);
    engine.input(msg32);
    let digest = sha256::Hash::from_engine(engine).to_byte_array();
    reduce_be_mod_n(&digest)
}

/// Sign a 32-byte digest (`msg32`, e.g. BIP-143 `SIGHASH_ALL | SIGHASH_FORKID` sighash) using
/// deterministic Bitcoin Cash 2019-05-15 Schnorr (`64` raw bytes: `r (32B) || s (32B)`).
///
/// Always executes mandatory post-sign [`verify_bch_schnorr`] before returning so an invalid
/// signature can never be serialized or broadcast.
pub fn sign_bch_schnorr(seckey: &[u8; 32], msg32: &[u8; 32]) -> BchResult<[u8; 64]> {
    let secp = secp_context();
    let mut sk = SecretKey::from_slice(seckey)
        .map_err(|e| BchError::Crypto(format!("invalid secp256k1 secret key: {e}")))?;
    let pk = PublicKey::from_secret_key(secp, &sk);
    let b_p: [u8; 33] = pk.serialize();

    let mut drbg = Rfc6979BchDrbg::new(seckey, msg32);

    let sig64 = loop {
        let k_bytes = drbg.next_valid_nonce();
        let mut k_sk = SecretKey::from_slice(k_bytes.as_slice())
            .map_err(|e| BchError::Crypto(format!("invalid RFC 6979 nonce scalar: {e}")))?;
        let r_point = PublicKey::from_secret_key(secp, &k_sk);
        let r_uncomp = r_point.serialize_uncompressed();
        let r_x: [u8; 32] = r_uncomp[1..33].try_into().expect("32-byte R.x");
        let r_y: [u8; 32] = r_uncomp[33..65].try_into().expect("32-byte R.y");

        // BCH 2019-05-15 canonicalization: require `jacobi(y(R), p) == +1`, NOT even Y!
        if !fp_is_quadratic_residue(&r_y) {
            k_sk = k_sk.negate();
        }

        let e_bytes = compute_bch_schnorr_challenge(&r_x, &b_p, msg32);
        let s_bytes = if e_bytes == [0u8; 32] {
            let out = k_sk.secret_bytes();
            k_sk.non_secure_erase();
            out
        } else {
            let e_scalar = Scalar::from_be_bytes(e_bytes)
                .map_err(|_| BchError::Crypto("BCH Schnorr challenge scalar out of range".into()))?;
            let mut ed = sk
                .mul_tweak(&e_scalar)
                .map_err(|e| BchError::Crypto(format!("BCH Schnorr e*d tweak failed: {e}")))?;
            // Constant-time, infallible conversion `SecretKey -> Scalar`.
            let ed_scalar = Scalar::from(ed);
            ed.non_secure_erase();
            match k_sk.add_tweak(&ed_scalar) {
                Ok(mut s_sk) => {
                    let out = s_sk.secret_bytes();
                    s_sk.non_secure_erase();
                    k_sk.non_secure_erase();
                    out
                }
                Err(_) => {
                    // `k + e*d ≡ 0 (mod n)` (probability ~2^-256): advance DRBG and retry.
                    k_sk.non_secure_erase();
                    continue;
                }
            }
        };

        let mut sig = [0u8; 64];
        sig[0..32].copy_from_slice(&r_x);
        sig[32..64].copy_from_slice(&s_bytes);
        break sig;
    };

    sk.non_secure_erase();

    // Mandatory post-sign local self-verification before ever returning signature bytes.
    if !verify_bch_schnorr(&b_p, msg32, &sig64) {
        return Err(BchError::Crypto(
            "BCH 2019-05-15 Schnorr post-sign self-verification failed".into(),
        ));
    }

    Ok(sig64)
}

/// Verify a 64-byte Bitcoin Cash 2019-05-15 Schnorr signature (`r (32B) || s (32B)`) against
/// `pubkey_bytes` (33-byte compressed `0x02`/`0x03` OR 65-byte uncompressed `0x04`; non-standard
/// hybrid `0x06`/`0x07` prefixes are rejected) and 32-byte digest `msg32`.
pub fn verify_bch_schnorr(pubkey_bytes: &[u8], msg32: &[u8; 32], sig64: &[u8; 64]) -> bool {
    // Reject non-standard hybrid `0x06`/`0x07` pubkey encodings explicitly.
    let is_compressed = pubkey_bytes.len() == 33 && matches!(pubkey_bytes[0], 0x02 | 0x03);
    let is_uncompressed = pubkey_bytes.len() == 65 && pubkey_bytes[0] == 0x04;
    if !is_compressed && !is_uncompressed {
        return false;
    }

    let Ok(pk) = PublicKey::from_slice(pubkey_bytes) else {
        return false;
    };

    let r: [u8; 32] = sig64[0..32].try_into().expect("32-byte r");
    let s: [u8; 32] = sig64[32..64].try_into().expect("32-byte s");
    if r >= SECP256K1_P_BE || s == [0u8; 32] {
        return false;
    }
    let Ok(s_scalar) = Scalar::from_be_bytes(s) else {
        return false;
    };

    // Challenge ALWAYS hashes the 33-byte compressed representation `B_P`.
    let b_p: [u8; 33] = pk.serialize();
    let e_bytes = compute_bch_schnorr_challenge(&r, &b_p, msg32);

    let secp = secp_context();
    let r_prime = if e_bytes == [0u8; 32] {
        let Ok(s_sk) = SecretKey::from_slice(&s) else {
            return false;
        };
        PublicKey::from_secret_key(secp, &s_sk)
    } else {
        let Ok(e_scalar) = Scalar::from_be_bytes(e_bytes) else {
            return false;
        };
        let Ok(ep) = pk.mul_tweak(secp, &e_scalar) else {
            return false;
        };
        let neg_ep = ep.negate(secp);
        // Computes `neg_ep + s * G = s*G - e*P` (returns Err if point at infinity).
        let Ok(pt) = neg_ep.add_exp_tweak(secp, &s_scalar) else {
            return false;
        };
        pt
    };

    let r_uncomp = r_prime.serialize_uncompressed();
    let rx: [u8; 32] = r_uncomp[1..33].try_into().expect("32-byte R'.x");
    let ry: [u8; 32] = r_uncomp[33..65].try_into().expect("32-byte R'.y");

    rx == r && fp_is_quadratic_residue(&ry)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bitcoin::secp256k1::Message;

    fn hex32(s: &str) -> [u8; 32] {
        hex::decode(s).unwrap().try_into().unwrap()
    }

    fn hex64(s: &str) -> [u8; 64] {
        hex::decode(s).unwrap().try_into().unwrap()
    }

    #[test]
    fn fp_is_quadratic_residue_checks_edge_cases_and_squares() {
        // Explicitly reject y == 0 and y >= p.
        assert!(!fp_is_quadratic_residue(&[0u8; 32]));
        assert!(!fp_is_quadratic_residue(&SECP256K1_P_BE));
        assert!(!fp_is_quadratic_residue(&[0xffu8; 32]));

        // y = 1 is QR; y = p - 1 is non-QR (since p ≡ 3 mod 4).
        let mut one = [0u8; 32];
        one[31] = 1;
        assert!(fp_is_quadratic_residue(&one));

        let mut p_minus_1 = SECP256K1_P_BE;
        p_minus_1[31] -= 1;
        assert!(!fp_is_quadratic_residue(&p_minus_1));

        // y = 2 is QR (p ≡ 7 mod 8); y = 3 is non-QR (p ≡ 7 mod 12).
        let mut two = [0u8; 32];
        two[31] = 2;
        assert!(fp_is_quadratic_residue(&two));

        let mut three = [0u8; 32];
        three[31] = 3;
        assert!(!fp_is_quadratic_residue(&three));

        // Generator G.y and its negation (p - G.y) MUST have opposite quadratic-residue status.
        let secp = secp_context();
        let g_sk = SecretKey::from_slice(&one).unwrap();
        let g_uncomp = PublicKey::from_secret_key(secp, &g_sk).serialize_uncompressed();
        let g_y: [u8; 32] = g_uncomp[33..65].try_into().unwrap();
        let neg_g_uncomp = PublicKey::from_secret_key(secp, &g_sk)
            .negate(secp)
            .serialize_uncompressed();
        let neg_g_y: [u8; 32] = neg_g_uncomp[33..65].try_into().unwrap();
        assert_ne!(
            fp_is_quadratic_residue(&g_y),
            fp_is_quadratic_residue(&neg_g_y)
        );
    }

    #[test]
    fn bch_2019_05_15_schnorr_deterministic_vectors_and_uncompressed_pubkey() {
        let secp = secp_context();

        // Vector 1: d = 1 (raw R has even Y and jacobi == +1).
        let mut d1 = [0u8; 32];
        d1[31] = 1;
        let msg1 = hex32("50568dfcea041ac4ecf8fe293c4681cc190085fd0211a72448d4a3b722da9e60");
        let expected_sig1 = hex64(
            "f1be7ffac409956a1eab59b978082d42ca92bd9b21875af2f9550d3e8f4748d7\
             7dae9229b547556be2a54fe6ac09b3892503d39fbf3c9094cac3ac3e812fd981",
        );
        let sig1 = sign_bch_schnorr(&d1, &msg1).unwrap();
        assert_eq!(sig1, expected_sig1);

        let pk1 = PublicKey::from_secret_key(secp, &SecretKey::from_slice(&d1).unwrap());
        assert!(verify_bch_schnorr(&pk1.serialize(), &msg1, &sig1));
        // Uncompressed 65-byte pubkey MUST also verify (proving challenge always uses 33B B_P).
        assert!(verify_bch_schnorr(
            &pk1.serialize_uncompressed(),
            &msg1,
            &sig1
        ));

        // Vector 2: d = 3 (raw R has ODD Y and jacobi == +1 -> kept without negating!).
        let mut d3 = [0u8; 32];
        d3[31] = 3;
        let msg3 = hex32("bf2027957ce8f2dee112ee206a3a8e25f223dabdc2546eca1be39e6246d125a1");
        let expected_sig3 = hex64(
            "8986061b5af25945aa6725210a0a6741c6d66c0175af70aac8ef41befc20f6b5\
             1199e60a305ef8b1f492e75e9dab34cafaffe97c04a3460261f1b37f4021fad5",
        );
        let sig3 = sign_bch_schnorr(&d3, &msg3).unwrap();
        assert_eq!(sig3, expected_sig3);
        let pk3 = PublicKey::from_secret_key(secp, &SecretKey::from_slice(&d3).unwrap());
        assert!(verify_bch_schnorr(&pk3.serialize(), &msg3, &sig3));

        // Domain separation: BCH Schnorr nonce R.x MUST differ from ECDSA RFC 6979 R.x on same (sk, m).
        let ecdsa_sig = secp.sign_ecdsa(
            &Message::from_digest_slice(&msg1).unwrap(),
            &SecretKey::from_slice(&d1).unwrap(),
        );
        assert_ne!(&ecdsa_sig.serialize_compact()[0..32], &sig1[0..32]);
    }

    #[test]
    fn jacobi_even_y_non_qr_negates_nonce_unlike_bip340_and_rejects_even_y_non_qr_sig() {
        // Explicit negative test: for d = 7 and this msg32, raw RFC 6979 nonce `k_raw` yields
        // point `R = k_raw * G` with EVEN Y-coordinate (`r_y[31] & 1 == 0`) AND `jacobi(R.y, p) == -1`!
        // - BIP-340 would keep `k_raw` (even Y), producing a signature that BCH MUST REJECT.
        // - BCH 2019-05-15 MUST negate `k_eff = n - k_raw`, producing odd Y with `jacobi == +1`.
        let secp = secp_context();
        let mut d7 = [0u8; 32];
        d7[31] = 7;
        let msg = hex32("ad8dfa367777691a2d5a86ee64a84d9b638efeaca2e97a5a67c549ff18100587");
        let expected_bch_sig = hex64(
            "0ca210a6783980c5a1d1baba127691c541419a8a09e318fea21159143373f064\
             feeced5ef1af6b77e021d56b5b642f771af060de5b093892edb7ce182cb99944",
        );

        let k_raw = rfc6979_generate_k_bch_schnorr(&d7, &msg);
        assert_eq!(
            *k_raw,
            hex32("dce809fcad7d565e12fd6fd1a5e1b1fb82bb88c5af05470f9185e9153d2fa16f")
        );
        let k_raw_sk = SecretKey::from_slice(k_raw.as_slice()).unwrap();
        let r_uncomp = PublicKey::from_secret_key(secp, &k_raw_sk).serialize_uncompressed();
        let r_x: [u8; 32] = r_uncomp[1..33].try_into().unwrap();
        let r_y: [u8; 32] = r_uncomp[33..65].try_into().unwrap();
        assert_eq!(r_y[31] & 1, 0, "R.y must be EVEN for this vector");
        assert!(
            !fp_is_quadratic_residue(&r_y),
            "R.y must be a quadratic NON-residue (jacobi == -1)"
        );

        // Construct the wrong BIP-340-style signature using un-negated `k_raw` (even Y, non-QR).
        let sk = SecretKey::from_slice(&d7).unwrap();
        let pk = PublicKey::from_secret_key(secp, &sk);
        let b_p = pk.serialize();
        let e_bytes = compute_bch_schnorr_challenge(&r_x, &b_p, &msg);
        let e_sc = Scalar::from_be_bytes(e_bytes).unwrap();
        let ed = sk.mul_tweak(&e_sc).unwrap();
        let wrong_s = k_raw_sk.add_tweak(&Scalar::from(ed)).unwrap().secret_bytes();
        let mut wrong_even_y_sig = [0u8; 64];
        wrong_even_y_sig[0..32].copy_from_slice(&r_x);
        wrong_even_y_sig[32..64].copy_from_slice(&wrong_s);
        assert!(
            !verify_bch_schnorr(&b_p, &msg, &wrong_even_y_sig),
            "BCH verifier MUST reject even-Y non-QR signature!"
        );

        // Our BCH 2019-05-15 signer negates `k_raw` and produces the exact valid BCH signature.
        let bch_sig = sign_bch_schnorr(&d7, &msg).unwrap();
        assert_eq!(bch_sig, expected_bch_sig);
        assert!(verify_bch_schnorr(&b_p, &msg, &bch_sig));
    }

    #[test]
    fn verifier_rejects_s_zero_overflows_hybrid_pubkeys_and_mutations() {
        let secp = secp_context();
        let sk_bytes = hex32("bed123a21c0e50b003d302e83e755a444cbd436dfc4ea6635696c49499e47da6");
        let msg = hex32("21fbd20b359eee7bfea88e837108be44a1a421e33a05a45bc832d3e1a7aa713a");
        let sig = sign_bch_schnorr(&sk_bytes, &msg).unwrap();
        let pk = PublicKey::from_secret_key(secp, &SecretKey::from_slice(&sk_bytes).unwrap());
        let pk_comp = pk.serialize();
        let pk_uncomp = pk.serialize_uncompressed();
        assert!(verify_bch_schnorr(&pk_comp, &msg, &sig));
        assert!(verify_bch_schnorr(&pk_uncomp, &msg, &sig));

        // Reject hybrid `0x06` / `0x07` pubkey prefix (even though libsecp256k1 parses them!).
        let mut hybrid = pk_uncomp;
        hybrid[0] = if (pk_uncomp[64] & 1) == 0 { 0x06 } else { 0x07 };
        assert!(PublicKey::from_slice(&hybrid).is_ok());
        assert!(
            !verify_bch_schnorr(&hybrid, &msg, &sig),
            "non-standard hybrid 0x06/0x07 pubkey must be rejected"
        );

        // Reject `s == 0`.
        let mut s_zero = sig;
        s_zero[32..64].fill(0);
        assert!(!verify_bch_schnorr(&pk_comp, &msg, &s_zero));

        // Reject `s >= n`.
        let mut s_ge_n = sig;
        s_ge_n[32..64].copy_from_slice(&SECP256K1_N_BE);
        assert!(!verify_bch_schnorr(&pk_comp, &msg, &s_ge_n));

        // Reject `r >= p`.
        let mut r_ge_p = sig;
        r_ge_p[0..32].copy_from_slice(&SECP256K1_P_BE);
        assert!(!verify_bch_schnorr(&pk_comp, &msg, &r_ge_p));

        // Reject mutated message, r, or s bit.
        let mut bad_msg = msg;
        bad_msg[0] ^= 0x01;
        assert!(!verify_bch_schnorr(&pk_comp, &bad_msg, &sig));

        let mut bad_r = sig;
        bad_r[31] ^= 0x01;
        assert!(!verify_bch_schnorr(&pk_comp, &msg, &bad_r));

        let mut bad_s = sig;
        bad_s[63] ^= 0x01;
        assert!(!verify_bch_schnorr(&pk_comp, &msg, &bad_s));
    }
}
