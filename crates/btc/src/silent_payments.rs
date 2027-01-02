//! Pure-Rust BIP-352 Silent Payments Sender (built on `secp256k1 0.30`).
//!
//! Supports BOTH:
//! - P2WPKH inputs (`is_taproot = false`, Funding Key SegWit wallet)
//! - P2TR inputs (`is_taproot = true`, NIP-BC Taproot wallet) with **double even-y
//!   normalization** per BIP-352:
//!   1. If internal key `P = d_internal * G` has odd y, negate `d_internal` before
//!      adding `t = tagged_hash("TapTweak", x(P))` to compute `d_tweaked`.
//!   2. If tweaked output key `Q = d_tweaked * G` STILL has odd y, negate `d_tweaked`
//!      again so `d_tweaked * G` has even y!

use std::collections::BTreeMap;
use std::sync::LazyLock;

use bech32::primitives::decode::CheckedHrpstring;
use bech32::{Bech32m, ByteIterExt, Fe32, Fe32IterExt, Hrp};
use secp256k1::{All, Parity, PublicKey, Scalar, Secp256k1, SecretKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::{BtcError, BtcResult};

static SECP30: LazyLock<Secp256k1<All>> = LazyLock::new(Secp256k1::new);

fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    let digest = Sha256::digest(data);
    let mut out = [0u8; 32];
    out.copy_from_slice(digest.as_slice());
    out
}

fn bip340_tagged_hash(tag: &[u8], data: &[u8]) -> [u8; 32] {
    let th = sha256_bytes(tag);
    let mut hasher = Sha256::new();
    hasher.update(th);
    hasher.update(th);
    hasher.update(data);
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(digest.as_slice());
    out
}

mod serde_fixed_bytes {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<const N: usize, S>(bytes: &[u8; N], serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&hex::encode(bytes))
    }

    pub fn deserialize<'de, const N: usize, D>(deserializer: D) -> Result<[u8; N], D::Error>
    where
        D: Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        let decoded = hex::decode(s.trim()).map_err(serde::de::Error::custom)?;
        decoded
            .try_into()
            .map_err(|v: Vec<u8>| serde::de::Error::invalid_length(v.len(), &format!("{N} bytes").as_str()))
    }
}

/// Decoded BIP-352 mainnet Silent Payment address (`sp1…`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SilentPaymentTarget {
    pub canonical: String,
    pub version: u8,
    /// 33-byte compressed `B_scan`.
    #[serde(with = "serde_fixed_bytes")]
    pub scan_pubkey: [u8; 33],
    /// 33-byte compressed `B_spend`.
    #[serde(with = "serde_fixed_bytes")]
    pub spend_pubkey: [u8; 33],
}

fn convert_5bit_to_8bit_strict(fes: &[Fe32]) -> BtcResult<Vec<u8>> {
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    let mut out = Vec::with_capacity((fes.len() * 5) / 8);
    for fe in fes {
        acc = (acc << 5) | u32::from(fe.to_u8());
        bits += 5;
        while bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xff) as u8);
        }
    }
    if bits >= 5 {
        return Err(BtcError::InvalidAddress(
            "Excess padding bits in Silent Payment address".into(),
        ));
    }
    let pad_mask = (1u32 << bits) - 1;
    if (acc & pad_mask) != 0 {
        return Err(BtcError::InvalidAddress(
            "Non-zero padding bits in Silent Payment address".into(),
        ));
    }
    Ok(out)
}

/// Decode and curve-validate a mainnet BIP-352 Silent Payment address (`sp1…`).
pub fn decode_silent_payment_address(addr: &str) -> BtcResult<SilentPaymentTarget> {
    let trimmed = addr.trim();
    if trimmed.is_empty() {
        return Err(BtcError::InvalidAddress(
            "Silent Payment address is empty".into(),
        ));
    }
    let has_lower = trimmed.bytes().any(|b| b.is_ascii_lowercase());
    let has_upper = trimmed.bytes().any(|b| b.is_ascii_uppercase());
    if has_lower && has_upper {
        return Err(BtcError::InvalidAddress(
            "Silent Payment address must not mix case".into(),
        ));
    }
    let checked = CheckedHrpstring::new::<Bech32m>(trimmed)
        .map_err(|e| BtcError::InvalidAddress(format!("Invalid BIP-352 Bech32m encoding: {e}")))?;
    if !checked.hrp().as_str().eq_ignore_ascii_case("sp") {
        return Err(BtcError::InvalidAddress(format!(
            "Unsupported Silent Payment HRP '{}' (expected 'sp')",
            checked.hrp().as_str()
        )));
    }
    let fes: Vec<Fe32> = checked.fe32_iter().collect();
    if fes.is_empty() {
        return Err(BtcError::InvalidAddress(
            "Empty Silent Payment payload".into(),
        ));
    }
    let version = fes[0].to_u8();
    if version != 0 {
        return Err(BtcError::InvalidAddress(format!(
            "Unsupported Silent Payment version {version} (expected 0)"
        )));
    }
    let payload = convert_5bit_to_8bit_strict(&fes[1..])?;
    if payload.len() != 66 {
        return Err(BtcError::InvalidAddress(format!(
            "Invalid BIP-352 payload length {} (expected 66)",
            payload.len()
        )));
    }

    let mut scan_pubkey = [0u8; 33];
    let mut spend_pubkey = [0u8; 33];
    scan_pubkey.copy_from_slice(&payload[..33]);
    spend_pubkey.copy_from_slice(&payload[33..66]);

    if !matches!(scan_pubkey[0], 0x02 | 0x03) || PublicKey::from_slice(&scan_pubkey).is_err() {
        return Err(BtcError::InvalidAddress(
            "Invalid BIP-352 B_scan public key".into(),
        ));
    }
    if !matches!(spend_pubkey[0], 0x02 | 0x03) || PublicKey::from_slice(&spend_pubkey).is_err() {
        return Err(BtcError::InvalidAddress(
            "Invalid BIP-352 B_spend public key".into(),
        ));
    }

    Ok(SilentPaymentTarget {
        canonical: trimmed.to_ascii_lowercase(),
        version,
        scan_pubkey,
        spend_pubkey,
    })
}

/// Encode validated 33-byte compressed `(B_scan, B_spend)` keys into a canonical mainnet `sp1…` address.
pub fn encode_silent_payment_address(
    scan_pubkey: &[u8; 33],
    spend_pubkey: &[u8; 33],
) -> BtcResult<String> {
    if !matches!(scan_pubkey[0], 0x02 | 0x03) || PublicKey::from_slice(scan_pubkey).is_err() {
        return Err(BtcError::InvalidKey("Invalid B_scan pubkey".into()));
    }
    if !matches!(spend_pubkey[0], 0x02 | 0x03) || PublicKey::from_slice(spend_pubkey).is_err() {
        return Err(BtcError::InvalidKey("Invalid B_spend pubkey".into()));
    }
    let mut payload = Vec::with_capacity(66);
    payload.extend_from_slice(scan_pubkey);
    payload.extend_from_slice(spend_pubkey);
    let mut fes = Vec::with_capacity(107);
    fes.push(Fe32::Q);
    fes.extend(payload.into_iter().bytes_to_fes());
    let hrp = Hrp::parse_unchecked("sp");
    Ok(fes.into_iter().with_checksum::<Bech32m>(&hrp).chars().collect())
}

/// Transaction input outpoint (display-order txid + vout) used to select the lexicographically
/// smallest serialized outpoint (`txid_internal_32bytes || vout_le4`) per BIP-352.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SilentPaymentOutpoint {
    pub txid_display_hex: String,
    pub vout: u32,
}

impl SilentPaymentOutpoint {
    pub fn serialize_wire(&self) -> BtcResult<[u8; 36]> {
        let mut txid_bytes = hex::decode(self.txid_display_hex.trim())
            .map_err(|e| BtcError::SilentPayment(format!("invalid outpoint txid hex: {e}")))?;
        if txid_bytes.len() != 32 {
            return Err(BtcError::SilentPayment(
                "outpoint txid must be 32 bytes".into(),
            ));
        }
        // Display order -> internal wire little-endian order
        txid_bytes.reverse();
        let mut out = [0u8; 36];
        out[..32].copy_from_slice(&txid_bytes);
        out[32..36].copy_from_slice(&self.vout.to_le_bytes());
        Ok(out)
    }
}

/// Input key script classification for BIP-352 private key scalar preparation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SilentPaymentInputKeyKind {
    /// P2WPKH / P2PKH / P2SH-P2WPKH compressed public key input (`is_taproot = false`).
    P2wpkh,
    /// P2TR key-path input where caller provides the untweaked internal secret key (e.g. Nostr `nsec`).
    /// Applies BIP-341 TapTweak AND double even-y parity normalization!
    P2trInternalKey,
    /// P2TR input where caller already holds the tweaked output secret key.
    /// Applies output even-y parity normalization!
    P2trTweakedOutputKey,
}

/// Eligible BIP-352 sender input private key.
pub struct SilentPaymentInputKey {
    pub outpoint: SilentPaymentOutpoint,
    pub secret_key: Zeroizing<[u8; 32]>,
    pub kind: SilentPaymentInputKeyKind,
}

impl std::fmt::Debug for SilentPaymentInputKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SilentPaymentInputKey")
            .field("outpoint", &self.outpoint)
            .field("kind", &self.kind)
            .field("secret_key", &"[REDACTED]")
            .finish()
    }
}

impl SilentPaymentInputKey {
    /// Convenience constructor taking `is_taproot` (`false` = P2WPKH, `true` = P2TR internal key).
    pub fn new(
        txid_display_hex: impl Into<String>,
        vout: u32,
        secret_key: [u8; 32],
        is_taproot: bool,
    ) -> Self {
        Self {
            outpoint: SilentPaymentOutpoint {
                txid_display_hex: txid_display_hex.into(),
                vout,
            },
            secret_key: Zeroizing::new(secret_key),
            kind: if is_taproot {
                SilentPaymentInputKeyKind::P2trInternalKey
            } else {
                SilentPaymentInputKeyKind::P2wpkh
            },
        }
    }

    pub fn p2wpkh(txid_display_hex: impl Into<String>, vout: u32, secret_key: [u8; 32]) -> Self {
        Self::new(txid_display_hex, vout, secret_key, false)
    }

    pub fn p2tr_internal(
        txid_display_hex: impl Into<String>,
        vout: u32,
        internal_secret_key: [u8; 32],
    ) -> Self {
        Self::new(txid_display_hex, vout, internal_secret_key, true)
    }

    pub fn p2tr_tweaked(
        txid_display_hex: impl Into<String>,
        vout: u32,
        tweaked_secret_key: [u8; 32],
    ) -> Self {
        Self {
            outpoint: SilentPaymentOutpoint {
                txid_display_hex: txid_display_hex.into(),
                vout,
            },
            secret_key: Zeroizing::new(tweaked_secret_key),
            kind: SilentPaymentInputKeyKind::P2trTweakedOutputKey,
        }
    }
}

/// Recipient specification for BIP-352 output derivation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SilentPaymentRecipient {
    pub address: String,
    pub scan_pubkey: [u8; 33],
    pub spend_pubkey: [u8; 33],
    pub amount_sats: u64,
}

impl SilentPaymentRecipient {
    pub fn from_address(addr: &str, amount_sats: u64) -> BtcResult<Self> {
        let decoded = decode_silent_payment_address(addr)?;
        Ok(Self {
            address: decoded.canonical,
            scan_pubkey: decoded.scan_pubkey,
            spend_pubkey: decoded.spend_pubkey,
            amount_sats,
        })
    }
}

/// Derived unique one-time P2TR output for a BIP-352 Silent Payment recipient.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DerivedSilentPaymentOutput {
    /// Original recipient Silent Payment address (`sp1…`).
    pub silent_payment_address: String,
    /// Per-`B_scan` output counter `k` (`0, 1, ...`).
    pub output_index_k: u32,
    /// 32-byte x-only Taproot output key `P_output.x`.
    pub output_xonly_key: [u8; 32],
    /// Mainnet Bech32m Taproot address (`bc1p…`).
    pub taproot_address: String,
    /// Exact 34-byte P2TR `scriptPubKey` (`[0x51, 0x20, P_output.x]`).
    #[serde(with = "serde_fixed_bytes")]
    pub script_pubkey: [u8; 34],
    pub amount_sats: u64,
}

/// Normalize an eligible input's private scalar according to BIP-352 rules.
///
/// For P2TR internal keys (`P2trInternalKey`), performs **double even-y normalization**:
/// 1. If `P = d_internal * G` has odd y, negate `d_internal` before applying `TapTweak(P)`.
/// 2. If `Q = d_tweaked * G` STILL has odd y, negate `d_tweaked` so `d_tweaked * G` has even y.
fn prepare_eligible_input_scalar(input: &SilentPaymentInputKey) -> BtcResult<SecretKey> {
    let secp = &*SECP30;
    let d = SecretKey::from_slice(input.secret_key.as_slice())
        .map_err(|e| BtcError::SilentPayment(format!("invalid input secret key: {e}")))?;

    match input.kind {
        SilentPaymentInputKeyKind::P2wpkh => Ok(d),
        SilentPaymentInputKeyKind::P2trInternalKey => {
            // Step 1: ensure internal key P = d_internal * G has even y before BIP-341 TapTweak.
            let (xonly_p, parity_p) = d.x_only_public_key(secp);
            let d_even_internal = if parity_p == Parity::Odd {
                d.negate()
            } else {
                d
            };
            let tweak_bytes = bip340_tagged_hash(b"TapTweak", &xonly_p.serialize());
            let tweak_scalar = Scalar::from_be_bytes(tweak_bytes).map_err(|_| {
                BtcError::SilentPayment("TapTweak scalar out of range".into())
            })?;
            let d_tweaked = d_even_internal.add_tweak(&tweak_scalar).map_err(|e| {
                BtcError::SilentPayment(format!("TapTweak addition failed: {e}"))
            })?;
            // Step 2: ensure tweaked output key Q = d_tweaked * G ALSO has even y per BIP-352!
            let (_xonly_q, parity_q) = d_tweaked.x_only_public_key(secp);
            let d_even_output = if parity_q == Parity::Odd {
                d_tweaked.negate()
            } else {
                d_tweaked
            };
            debug_assert_eq!(d_even_output.x_only_public_key(secp).1, Parity::Even);
            Ok(d_even_output)
        }
        SilentPaymentInputKeyKind::P2trTweakedOutputKey => {
            let (_xonly_q, parity_q) = d.x_only_public_key(secp);
            let d_even_output = if parity_q == Parity::Odd {
                d.negate()
            } else {
                d
            };
            Ok(d_even_output)
        }
    }
}

/// Derive unique BIP-352 P2TR outputs for one or more Silent Payment recipients.
///
/// - `all_tx_outpoints`: ALL outpoints spent by the transaction (determines lexicographically
///   smallest wire outpoint `txid_internal_32bytes || vout_le4`).
/// - `eligible_keys`: private keys of eligible inputs (P2WPKH and/or P2TR).
/// - `recipients`: list of BIP-352 recipients (grouped by `B_scan` with counter `k = 0, 1, ...`,
///   preserving caller recipient order in the returned `Vec`).
pub fn derive_silent_payment_outputs(
    all_tx_outpoints: &[SilentPaymentOutpoint],
    eligible_keys: &[SilentPaymentInputKey],
    recipients: &[SilentPaymentRecipient],
) -> BtcResult<Vec<DerivedSilentPaymentOutput>> {
    if all_tx_outpoints.is_empty() {
        return Err(BtcError::SilentPayment(
            "Transaction must have at least one outpoint".into(),
        ));
    }
    if eligible_keys.is_empty() {
        return Err(BtcError::SilentPayment(
            "At least one eligible P2WPKH or P2TR input key is required".into(),
        ));
    }
    if recipients.is_empty() {
        return Ok(Vec::new());
    }

    let secp = &*SECP30;

    // 1. Lexicographically smallest serialized outpoint across ALL tx inputs.
    let mut smallest_outpoint: Option<[u8; 36]> = None;
    for op in all_tx_outpoints {
        let wire = op.serialize_wire()?;
        smallest_outpoint = Some(match smallest_outpoint {
            None => wire,
            Some(prev) => prev.min(wire),
        });
    }
    let smallest_outpoint = smallest_outpoint.expect("non-empty outpoints");

    // 2. Sum normalized eligible input secret keys: a_sum = sum(d_i) mod n.
    let mut a_sum: Option<SecretKey> = None;
    for key in eligible_keys {
        let d_i = prepare_eligible_input_scalar(key)?;
        a_sum = Some(match a_sum {
            None => d_i,
            Some(acc) => {
                let scalar_i = Scalar::from_be_bytes(d_i.secret_bytes()).map_err(|_| {
                    BtcError::SilentPayment("input scalar out of range".into())
                })?;
                acc.add_tweak(&scalar_i).map_err(|_| {
                    BtcError::SilentPayment(
                        "sum of eligible input private keys is zero (invalid BIP-352 input set)"
                            .into(),
                    )
                })?
            }
        });
    }
    let a_sum = a_sum.expect("non-empty eligible keys");
    let a_sum_pub = PublicKey::from_secret_key(secp, &a_sum);

    // 3. input_hash = tagged_hash("BIP0352/Inputs", smallest_outpoint || A_sum_compressed)
    let mut hash_input = [0u8; 69];
    hash_input[..36].copy_from_slice(&smallest_outpoint);
    hash_input[36..69].copy_from_slice(&a_sum_pub.serialize());
    let input_hash_bytes = bip340_tagged_hash(b"BIP0352/Inputs", &hash_input);
    let input_hash_scalar = Scalar::from_be_bytes(input_hash_bytes)
        .map_err(|_| BtcError::SilentPayment("BIP0352/Inputs hash scalar out of range".into()))?;

    // 4. Scalar factor = input_hash * a_sum mod n.
    let ecdh_scalar_sk = a_sum
        .mul_tweak(&input_hash_scalar)
        .map_err(|e| BtcError::SilentPayment(format!("input_hash * a_sum failed: {e}")))?;
    let ecdh_scalar = Scalar::from_be_bytes(ecdh_scalar_sk.secret_bytes())
        .map_err(|_| BtcError::SilentPayment("ECDH scalar out of range".into()))?;

    // 5. Group by B_scan (tracking per-group counter k = 0, 1, ...) while preserving output order.
    let mut scan_counters: BTreeMap<[u8; 33], u32> = BTreeMap::new();
    let mut scan_ecdh_cache: BTreeMap<[u8; 33], [u8; 33]> = BTreeMap::new();
    let mut outputs = Vec::with_capacity(recipients.len());
    let hrp = Hrp::parse_unchecked("bc");

    for r in recipients {
        let b_spend = PublicKey::from_slice(&r.spend_pubkey)
            .map_err(|e| BtcError::SilentPayment(format!("invalid B_spend pubkey: {e}")))?;
        let ecdh_compressed = if let Some(cached) = scan_ecdh_cache.get(&r.scan_pubkey) {
            *cached
        } else {
            let b_scan = PublicKey::from_slice(&r.scan_pubkey)
                .map_err(|e| BtcError::SilentPayment(format!("invalid B_scan pubkey: {e}")))?;
            let shared_point = b_scan
                .mul_tweak(secp, &ecdh_scalar)
                .map_err(|e| BtcError::SilentPayment(format!("BIP-352 ECDH failed: {e}")))?;
            let ser = shared_point.serialize();
            scan_ecdh_cache.insert(r.scan_pubkey, ser);
            ser
        };

        let k = *scan_counters.get(&r.scan_pubkey).unwrap_or(&0);
        scan_counters.insert(r.scan_pubkey, k.checked_add(1).ok_or_else(|| {
            BtcError::SilentPayment("BIP-352 recipient output counter overflow".into())
        })?);

        let mut shared_secret_input = [0u8; 37];
        shared_secret_input[..33].copy_from_slice(&ecdh_compressed);
        shared_secret_input[33..37].copy_from_slice(&k.to_be_bytes());
        let t_k_bytes = bip340_tagged_hash(b"BIP0352/SharedSecret", &shared_secret_input);
        let t_k_scalar = Scalar::from_be_bytes(t_k_bytes).map_err(|_| {
            BtcError::SilentPayment("BIP0352/SharedSecret scalar out of range".into())
        })?;

        let p_out = b_spend
            .add_exp_tweak(secp, &t_k_scalar)
            .map_err(|e| BtcError::SilentPayment(format!("B_spend + t_k*G failed: {e}")))?;
        let (xonly_out, _parity) = p_out.x_only_public_key();
        let output_xonly_key = xonly_out.serialize();
        let taproot_address = bech32::segwit::encode_v1(hrp, &output_xonly_key)
            .map_err(|e| BtcError::SilentPayment(format!("P2TR bech32m encode failed: {e}")))?;

        let mut script_pubkey = [0u8; 34];
        script_pubkey[0] = 0x51; // OP_1
        script_pubkey[1] = 0x20; // PUSHBYTES_32
        script_pubkey[2..34].copy_from_slice(&output_xonly_key);

        outputs.push(DerivedSilentPaymentOutput {
            silent_payment_address: r.address.clone(),
            output_index_k: k,
            output_xonly_key,
            taproot_address,
            script_pubkey,
            amount_sats: r.amount_sats,
        });
    }

    Ok(outputs)
}

#[cfg(test)]
mod tests {
    use super::*;

    const OFFICIAL_SP_ADDR: &str = "sp1qqgste7k9hx0qftg6qmwlkqtwuy6cycyavzmzj85c6qdfhjdpdjtdgqjuexzk6murw56suy3e0rd2cgqvycxttddwsvgxe2usfpxumr70xc9pkqwv";
    const TXID_1: &str = "169e1e83e930853391bc6f35f605c6754cfead57cf8387639d3b4096c54f18f4";
    const TXID_2: &str = "0000000000000000000000000000000000000000000000000000000000000001";

    #[test]
    fn bip352_p2wpkh_single_and_multi_output_matches_verified_vectors() {
        let recipient0 = SilentPaymentRecipient::from_address(OFFICIAL_SP_ADDR, 10_000).unwrap();
        let recipient1 = SilentPaymentRecipient::from_address(OFFICIAL_SP_ADDR, 20_000).unwrap();

        let key = SilentPaymentInputKey::p2wpkh(TXID_1, 0, [0x11u8; 32]);
        let ops = vec![key.outpoint.clone()];

        let derived = derive_silent_payment_outputs(&ops, &[key], &[recipient0, recipient1]).unwrap();
        assert_eq!(derived.len(), 2);
        assert_eq!(derived[0].output_index_k, 0);
        assert_eq!(derived[1].output_index_k, 1);
        assert_eq!(
            hex::encode(derived[0].output_xonly_key),
            "b2c88c9e19d8f13d16186090c167478f9a8057904685507986e80a168b944cc1"
        );
        assert_eq!(
            hex::encode(derived[1].output_xonly_key),
            "c997c6e453ceca998e502676f25fdac13c5c89be22ec7ef71b5194e24da73929"
        );
        assert!(derived[0].taproot_address.starts_with("bc1p"));
        assert!(derived[1].taproot_address.starts_with("bc1p"));
        assert_ne!(derived[0].taproot_address, derived[1].taproot_address);
    }

    #[test]
    fn bip352_p2tr_double_odd_y_normalization_and_mixed_inputs_match_verified_vectors() {
        let recipient = SilentPaymentRecipient::from_address(OFFICIAL_SP_ADDR, 50_000).unwrap();

        // d_internal = 6 has ODD-y internal key P AND ODD-y tweaked output key Q!
        let mut d_double_odd = [0u8; 32];
        d_double_odd[31] = 6;
        let tr_key = SilentPaymentInputKey::p2tr_internal(TXID_1, 0, d_double_odd);
        let ops_tr = vec![tr_key.outpoint.clone()];

        let derived_tr =
            derive_silent_payment_outputs(&ops_tr, &[tr_key], std::slice::from_ref(&recipient))
                .unwrap();
        assert_eq!(
            hex::encode(derived_tr[0].output_xonly_key),
            "8430a9a83f936e73885e2fe6f8771571fed0724eae906ef97d489b0666d0d8f5"
        );

        // Mixed P2WPKH + double-odd-y P2TR inputs with outpoint lexicographical selection
        let k_wpkh = SilentPaymentInputKey::p2wpkh(TXID_1, 0, [0x11u8; 32]);
        let k_tr = SilentPaymentInputKey::p2tr_internal(TXID_2, 1, d_double_odd);
        let ops_mixed = vec![k_wpkh.outpoint.clone(), k_tr.outpoint.clone()];
        let derived_mixed =
            derive_silent_payment_outputs(&ops_mixed, &[k_wpkh, k_tr], &[recipient]).unwrap();
        assert_eq!(
            hex::encode(derived_mixed[0].output_xonly_key),
            "a6f6a5e18d68866e606cd989a77a9029e7df9a2a778b830dc05dae62eb49e136"
        );
    }

    #[test]
    fn bip352_rejects_cancelling_zero_sum_input_keys() {
        let recipient = SilentPaymentRecipient::from_address(OFFICIAL_SP_ADDR, 10_000).unwrap();
        let sk1 = SecretKey::from_slice(&[0x22u8; 32]).unwrap();
        let sk2 = sk1.negate();
        let k1 = SilentPaymentInputKey::p2wpkh(TXID_1, 0, sk1.secret_bytes());
        let k2 = SilentPaymentInputKey::p2wpkh(TXID_2, 1, sk2.secret_bytes());
        let ops = vec![k1.outpoint.clone(), k2.outpoint.clone()];
        let err = derive_silent_payment_outputs(&ops, &[k1, k2], &[recipient])
            .expect_err("zero-sum input keys must be rejected");
        assert!(err.to_string().contains("zero"));
    }
}
