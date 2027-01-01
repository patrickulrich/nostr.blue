//! Pure-Rust BOLT12 Offer (`lno1…`) parser & amount classifier (NUT-25).
//!
//! Decodes BOLT12 offers directly without pulling `lightning` or `cdk` into
//! Web WASM:
//! - Unchecksummed bech32 per BOLT12 (supports `+` concatenation with whitespace,
//!   case-insensitive ASCII with no mixed-case strings)
//! - Canonical BigSize TLV stream (strictly ascending types, valid odd/even
//!   rules for offer TLV ranges `1..80` and `1_000_000_000..2_000_000_000`)
//! - Extracts `offer_currency` (type 6), `offer_amount` (type 8, truncated
//!   big-endian `tu64`), `offer_description` (type 10), `offer_absolute_expiry`
//!   (type 14), `offer_paths` (type 16), and `offer_issuer_id` (type 22).

/// Amount classification for a BOLT12 offer input (NUT-25).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bolt12Amount {
    /// Offer carries a fixed BTC amount (millisatoshis).
    Fixed(u64),
    /// Offer is amountless or fiat-denominated — the payer must supply sats.
    Amountless,
    /// Not a decodable `lno1…` offer.
    Undecodable,
}

/// Bitcoin mainnet genesis block hash in internal byte order (BOLT12 `offer_chains` default).
pub const BITCOIN_MAINNET_CHAIN_HASH: [u8; 32] = [
    0x6f, 0xe2, 0x8c, 0x0a, 0xb6, 0xf1, 0xb3, 0x72, 0xc1, 0xa6, 0xa2, 0x46, 0xae, 0x63, 0xf7, 0x4f,
    0x93, 0x1e, 0x83, 0x65, 0xe1, 0x5a, 0x08, 0x9c, 0x68, 0xd6, 0x19, 0x00, 0x00, 0x00, 0x00, 0x00,
];

/// Decoded BOLT12 offer summary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bolt12OfferSummary {
    /// Fixed BTC amount in millisatoshis, or `None` if amountless or fiat-denominated.
    pub amount_msat: Option<u64>,
    /// ISO-4217 3-letter uppercase currency code when fiat-denominated.
    pub currency: Option<String>,
    /// Raw offer amount in currency minor units (or msats when `currency.is_none()`).
    pub raw_amount: Option<u64>,
    /// Human-readable description, if present.
    pub description: Option<String>,
    /// Absolute UNIX expiry timestamp in seconds, if present.
    pub absolute_expiry: Option<u64>,
    /// Maximum quantity allowed per invoice request (TLV 20), if present (`Some(0)` = unbounded).
    pub quantity_max: Option<u64>,
    /// Explicit `offer_chains` (TLV 2) chain hashes; empty means Bitcoin mainnet per BOLT12.
    pub chains: Vec<[u8; 32]>,
    /// Issuer node pubkey (33-byte compressed secp256k1, TLV 22), if present.
    pub issuer_id: Option<[u8; 33]>,
    /// Whether the offer carries blinded `offer_paths` (TLV 16).
    pub has_paths: bool,
    /// Terminal hop `blinded_node_id`s (33-byte compressed secp256k1 pubkeys) extracted
    /// from every `BlindedMessagePath` in `offer_paths` (TLV 16), in wire order.
    pub path_terminal_node_ids: Vec<[u8; 33]>,
}

impl Bolt12OfferSummary {
    /// Per BOLT12, absent `offer_chains` implies Bitcoin mainnet; otherwise Bitcoin mainnet's
    /// chain hash must appear in `chains`.
    pub fn supports_mainnet(&self) -> bool {
        self.chains.is_empty() || self.chains.contains(&BITCOIN_MAINNET_CHAIN_HASH)
    }

    /// Returns `true` if `absolute_expiry` is set and `now_secs >= absolute_expiry`.
    pub fn is_expired_at(&self, now_secs: u64) -> bool {
        self.absolute_expiry.is_some_and(|exp| now_secs >= exp)
    }
}

const BECH32_CHARSET: &[u8; 32] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";

fn decode_bech32_char(b: u8) -> Option<u8> {
    let lower = b.to_ascii_lowercase();
    BECH32_CHARSET.iter().position(|&c| c == lower).map(|i| i as u8)
}

/// Strip BOLT12 `+` line-continuation markers (`+<optional ASCII whitespace>`).
fn strip_bolt12_continuations(trimmed: &str) -> String {
    let mut cleaned = String::with_capacity(trimmed.len());
    let mut chars = trimmed.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '+' {
            while chars.peek().is_some_and(|w| w.is_ascii_whitespace()) {
                chars.next();
            }
            continue;
        }
        cleaned.push(c);
    }
    cleaned
}

/// Decode a BOLT12 unchecksummed bech32 string (`<hrp>1…`) into raw TLV bytes.
///
/// Per BOLT12:
/// - Must be all lowercase or all uppercase (no mixed case).
/// - Supports `+` followed by optional whitespace to split long strings.
/// - HRP must match `expected_hrp` (ASCII case-insensitive).
/// - No 6-character bech32 checksum is present; trailing bits < 5 must be zero.
pub(crate) fn decode_bolt12_bech32_with_hrp(
    input: &str,
    expected_hrp: &str,
) -> Result<Vec<u8>, &'static str> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("empty BOLT12 string");
    }

    let cleaned = strip_bolt12_continuations(trimmed);

    let has_lower = cleaned.bytes().any(|b| b.is_ascii_lowercase());
    let has_upper = cleaned.bytes().any(|b| b.is_ascii_uppercase());
    if has_lower && has_upper {
        return Err("mixed case in BOLT12 string");
    }

    let sep = cleaned.rfind('1').ok_or("missing bech32 separator")?;
    let hrp = &cleaned[..sep];
    if !hrp.eq_ignore_ascii_case(expected_hrp) {
        return Err("invalid BOLT12 HRP");
    }
    let data_part = &cleaned[sep + 1..];
    if data_part.is_empty() {
        return Err("empty BOLT12 data part");
    }

    let mut data5 = Vec::with_capacity(data_part.len());
    for b in data_part.bytes() {
        let v = decode_bech32_char(b).ok_or("invalid bech32 character")?;
        data5.push(v);
    }

    // Convert 5-bit groups to 8-bit bytes without padding; per BOLT12, leftover
    // bits (< 5) are ignored only if zero (or strictly < 5 bits).
    let mut out = Vec::with_capacity((data5.len() * 5) / 8);
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    for v in data5 {
        acc = (acc << 5) | u32::from(v);
        bits += 5;
        while bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xff) as u8);
        }
    }
    if bits >= 5 {
        return Err("excess padding bits in BOLT12 data");
    }
    let mask = (1u32 << bits) - 1;
    if (acc & mask) != 0 {
        return Err("non-zero padding bits in BOLT12 data");
    }
    Ok(out)
}

/// Encode raw TLV bytes into canonical lowercase unchecksummed BOLT12 bech32 (`<hrp>1…`).
#[allow(dead_code)]
pub(crate) fn encode_bolt12_bech32_with_hrp(hrp: &str, payload: &[u8]) -> String {
    let mut out = String::with_capacity(hrp.len() + 1 + (payload.len() * 8).div_ceil(5));
    out.push_str(&hrp.to_ascii_lowercase());
    out.push('1');
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    for &b in payload {
        acc = (acc << 8) | u32::from(b);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(BECH32_CHARSET[((acc >> bits) & 0x1f) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(BECH32_CHARSET[((acc << (5 - bits)) & 0x1f) as usize] as char);
    }
    out
}

fn decode_bolt12_bech32(input: &str) -> Result<Vec<u8>, &'static str> {
    decode_bolt12_bech32_with_hrp(input, "lno")
        .map_err(|e| if e == "invalid BOLT12 HRP" { "invalid BOLT12 offer HRP (expected lno)" } else { e })
}

pub(crate) fn read_bigsize(bytes: &[u8], pos: &mut usize) -> Result<u64, &'static str> {
    let first = *bytes.get(*pos).ok_or("unexpected EOF in BigSize")?;
    *pos += 1;
    match first {
        0x00..=0xfc => Ok(u64::from(first)),
        0xfd => {
            if *pos + 2 > bytes.len() {
                return Err("truncated BigSize u16");
            }
            let v = u16::from_be_bytes([bytes[*pos], bytes[*pos + 1]]);
            *pos += 2;
            if v < 0xfd {
                return Err("non-canonical BigSize u16");
            }
            Ok(u64::from(v))
        }
        0xfe => {
            if *pos + 4 > bytes.len() {
                return Err("truncated BigSize u32");
            }
            let v = u32::from_be_bytes([
                bytes[*pos],
                bytes[*pos + 1],
                bytes[*pos + 2],
                bytes[*pos + 3],
            ]);
            *pos += 4;
            if v < 0x10000 {
                return Err("non-canonical BigSize u32");
            }
            Ok(u64::from(v))
        }
        0xff => {
            if *pos + 8 > bytes.len() {
                return Err("truncated BigSize u64");
            }
            let v = u64::from_be_bytes([
                bytes[*pos],
                bytes[*pos + 1],
                bytes[*pos + 2],
                bytes[*pos + 3],
                bytes[*pos + 4],
                bytes[*pos + 5],
                bytes[*pos + 6],
                bytes[*pos + 7],
            ]);
            *pos += 8;
            if v < 0x1_0000_0000 {
                return Err("non-canonical BigSize u64");
            }
            Ok(v)
        }
    }
}

/// Write a canonical BOLT1 BigSize integer to `out`.
pub(crate) fn write_bigsize(val: u64, out: &mut Vec<u8>) {
    if val < 0xfd {
        out.push(val as u8);
    } else if val <= 0xffff {
        out.push(0xfd);
        out.extend_from_slice(&(val as u16).to_be_bytes());
    } else if val <= 0xffff_ffff {
        out.push(0xfe);
        out.extend_from_slice(&(val as u32).to_be_bytes());
    } else {
        out.push(0xff);
        out.extend_from_slice(&val.to_be_bytes());
    }
}

/// Encode a canonical BOLT1 BigSize integer into a fresh byte vector.
pub(crate) fn encode_bigsize(val: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(9);
    write_bigsize(val, &mut out);
    out
}

/// Decode BOLT12 `tu64` (`HighZeroBytesDroppedBigSize`): 0..=8 big-endian bytes,
/// with no leading zero bytes.
pub(crate) fn read_tu64(val: &[u8]) -> Result<u64, &'static str> {
    if val.len() > 8 {
        return Err("tu64 exceeds 8 bytes");
    }
    if val.first() == Some(&0) {
        return Err("non-canonical leading zero in tu64");
    }
    let mut out = 0u64;
    for &b in val {
        out = (out << 8) | u64::from(b);
    }
    Ok(out)
}

/// Encode a canonical BOLT12 `tu64` (`HighZeroBytesDroppedBigSize`).
#[allow(dead_code)]
pub(crate) fn encode_tu64(val: u64) -> Vec<u8> {
    if val == 0 {
        return Vec::new();
    }
    let be = val.to_be_bytes();
    let first_non_zero = be.iter().position(|&b| b != 0).unwrap_or(8);
    be[first_non_zero..].to_vec()
}

fn decode_tu64(val: &[u8]) -> Result<u64, &'static str> {
    read_tu64(val)
}

/// Parse BOLT4/BOLT12 `offer_paths` (TLV 16): a non-empty concatenation of
/// `BlindedMessagePath` records filling `val` with exact byte boundaries.
///
/// Each `BlindedPath` has wire layout:
/// - `introduction_node`:
///   - `0x00` / `0x01` + 8-byte big-endian `short_channel_id` (directed SCID), OR
///   - `0x02` / `0x03` + 32 bytes (33-byte compressed secp256k1 pubkey)
/// - `blinding_point`: 33-byte compressed secp256k1 pubkey
/// - `num_hops`: `u8` (`>= 1`)
/// - `num_hops` × `BlindedHop`:
///   - `blinded_node_id`: 33-byte compressed secp256k1 pubkey
///   - `encrypted_payload`: `u16_be` length + payload bytes
///
/// Returns every path's final hop `blinded_node_id` (`last_hop.blinded_node_id`)
/// for BOLT12 `invoice_node_id` signing-key binding.
fn parse_offer_paths_terminal_node_ids(val: &[u8]) -> Result<Vec<[u8; 33]>, &'static str> {
    if val.is_empty() {
        return Err("empty offer_paths");
    }
    let mut pos = 0usize;
    let mut terminals: Vec<[u8; 33]> = Vec::new();
    while pos < val.len() {
        let first = val[pos];
        match first {
            0x00 | 0x01 => {
                let end = pos
                    .checked_add(9)
                    .filter(|&e| e <= val.len())
                    .ok_or("truncated blinded path introduction SCID")?;
                pos = end;
            }
            0x02 | 0x03 => {
                let end = pos
                    .checked_add(33)
                    .filter(|&e| e <= val.len())
                    .ok_or("truncated blinded path introduction pubkey")?;
                if secp256k1::PublicKey::from_slice(&val[pos..end]).is_err() {
                    return Err("invalid blinded path introduction pubkey");
                }
                pos = end;
            }
            _ => return Err("invalid blinded path introduction node tag"),
        }

        // `blinding_point`: 33-byte compressed secp256k1 pubkey.
        let bp_end = pos
            .checked_add(33)
            .filter(|&e| e <= val.len())
            .ok_or("truncated blinded path blinding_point")?;
        if secp256k1::PublicKey::from_slice(&val[pos..bp_end]).is_err() {
            return Err("invalid blinded path blinding_point pubkey");
        }
        pos = bp_end;

        // `num_hops`: u8 >= 1.
        let num_hops = *val.get(pos).ok_or("truncated blinded path num_hops")?;
        pos += 1;
        if num_hops == 0 {
            return Err("blinded path must contain at least one hop");
        }

        let mut last_hop_node_id = [0u8; 33];
        for _ in 0..num_hops {
            let pk_end = pos
                .checked_add(33)
                .filter(|&e| e <= val.len())
                .ok_or("truncated blinded hop node_id")?;
            let pk_slice = &val[pos..pk_end];
            if secp256k1::PublicKey::from_slice(pk_slice).is_err() {
                return Err("invalid blinded hop node_id pubkey");
            }
            last_hop_node_id.copy_from_slice(pk_slice);
            pos = pk_end;

            let len_end = pos
                .checked_add(2)
                .filter(|&e| e <= val.len())
                .ok_or("truncated blinded hop encrypted_payload length")?;
            let payload_len = u16::from_be_bytes([val[pos], val[pos + 1]]) as usize;
            pos = len_end;

            let payload_end = pos
                .checked_add(payload_len)
                .filter(|&e| e <= val.len())
                .ok_or("truncated blinded hop encrypted_payload")?;
            pos = payload_end;
        }

        if !terminals.contains(&last_hop_node_id) {
            terminals.push(last_hop_node_id);
        }
    }
    if terminals.is_empty() {
        return Err("empty offer_paths");
    }
    Ok(terminals)
}

/// Decode and validate a BOLT12 offer (`lno1…`).
pub fn decode_bolt12_offer(input: &str) -> Result<Bolt12OfferSummary, &'static str> {
    let bytes = decode_bolt12_bech32(input)?;
    if bytes.is_empty() {
        return Err("empty BOLT12 TLV stream");
    }

    let mut pos = 0usize;
    let mut prev_type: Option<u64> = None;

    let mut currency: Option<String> = None;
    let mut raw_amount: Option<u64> = None;
    let mut description: Option<String> = None;
    let mut absolute_expiry: Option<u64> = None;
    let mut quantity_max: Option<u64> = None;
    let mut chains: Vec<[u8; 32]> = Vec::new();
    let mut has_paths = false;
    let mut path_terminal_node_ids: Vec<[u8; 33]> = Vec::new();
    let mut issuer_id: Option<[u8; 33]> = None;

    while pos < bytes.len() {
        let tlv_type = read_bigsize(&bytes, &mut pos)?;
        if let Some(prev) = prev_type
            && tlv_type <= prev
        {
            return Err("BOLT12 TLV types not strictly ascending");
        }
        prev_type = Some(tlv_type);

        // Offer TLV types must fall in 1..80 or 1_000_000_000..2_000_000_000
        let in_offer_range = (1..80).contains(&tlv_type);
        let in_experimental_range = (1_000_000_000..2_000_000_000).contains(&tlv_type);
        if !in_offer_range && !in_experimental_range {
            return Err("BOLT12 TLV type outside valid offer range");
        }

        let len = read_bigsize(&bytes, &mut pos)?;
        let len_usize = usize::try_from(len).map_err(|_| "TLV length overflow")?;
        let end = pos
            .checked_add(len_usize)
            .filter(|&e| e <= bytes.len())
            .ok_or("truncated BOLT12 TLV value")?;
        let val = &bytes[pos..end];
        pos = end;

        match tlv_type {
            2 => {
                // offer_chains: sequence of 32-byte chain hashes
                if val.is_empty() || !val.len().is_multiple_of(32) {
                    return Err("invalid offer_chains length");
                }
                for chunk in val.as_chunks::<32>().0 {
                    chains.push(*chunk);
                }
            }
            4 => {
                // offer_metadata: arbitrary bytes
            }
            6 => {
                // offer_currency: 3 uppercase ASCII bytes (ISO 4217)
                if val.len() != 3 || !val.iter().all(|b| b.is_ascii_uppercase()) {
                    return Err("invalid offer_currency");
                }
                currency = Some(std::str::from_utf8(val).map_err(|_| "invalid UTF-8")?.to_string());
            }
            8 => {
                // offer_amount: tu64
                raw_amount = Some(decode_tu64(val)?);
            }
            10 => {
                // offer_description: UTF-8 string
                description = Some(
                    std::str::from_utf8(val)
                        .map_err(|_| "invalid UTF-8 in offer_description")?
                        .to_string(),
                );
            }
            12 => {
                // offer_features: bitflags bytes
            }
            14 => {
                // offer_absolute_expiry: tu64
                absolute_expiry = Some(decode_tu64(val)?);
            }
            16 => {
                // offer_paths: non-empty blinded message paths (BOLT4/BOLT12)
                path_terminal_node_ids = parse_offer_paths_terminal_node_ids(val)?;
                has_paths = true;
            }
            18 => {
                // offer_issuer: UTF-8 string
                std::str::from_utf8(val).map_err(|_| "invalid UTF-8 in offer_issuer")?;
            }
            20 => {
                // offer_quantity_max: tu64
                quantity_max = Some(decode_tu64(val)?);
            }
            22 => {
                // offer_issuer_id: valid 33-byte compressed secp256k1 pubkey
                if val.len() != 33 || secp256k1::PublicKey::from_slice(val).is_err() {
                    return Err("invalid offer_issuer_id pubkey");
                }
                let mut pk = [0u8; 33];
                pk.copy_from_slice(val);
                issuer_id = Some(pk);
            }
            other => {
                // Per BOLT12 "it's ok to be odd": unknown even types are invalid.
                if other % 2 == 0 {
                    return Err("unknown even BOLT12 offer TLV type");
                }
            }
        }
    }

    // BOLT12 semantic rules (matching `lightning::offers::offer::OfferContents::try_from`):
    // 1. Must have offer_issuer_id OR offer_paths.
    if issuer_id.is_none() && !has_paths {
        return Err("BOLT12 offer missing both offer_issuer_id and offer_paths");
    }
    // 2. If offer_currency is set, offer_amount MUST also be set.
    if currency.is_some() && raw_amount.is_none() {
        return Err("BOLT12 offer has offer_currency without offer_amount");
    }
    // 3. If offer_amount is set, offer_description MUST also be set (per BOLT12 §Requirements for Offers).
    if raw_amount.is_some() && description.is_none() {
        return Err("BOLT12 offer has offer_amount without offer_description");
    }

    let amount_msat = match (&currency, raw_amount) {
        (None, Some(msat)) => Some(msat),
        _ => None,
    };

    Ok(Bolt12OfferSummary {
        amount_msat,
        currency,
        raw_amount,
        description,
        absolute_expiry,
        quantity_max,
        chains,
        issuer_id,
        has_paths,
        path_terminal_node_ids,
    })
}

/// Decode a BOLT12 offer and reject offers that explicitly restrict `offer_chains`
/// to non-mainnet networks (testnet/signet/regtest).
pub fn decode_mainnet_bolt12_offer(input: &str) -> Result<Bolt12OfferSummary, &'static str> {
    let summary = decode_bolt12_offer(input)?;
    if !summary.supports_mainnet() {
        return Err("BOLT12 offer is not valid for Bitcoin mainnet");
    }
    Ok(summary)
}

/// Validate and canonicalize a BOLT12 offer (`lno1…`): trims surrounding
/// whitespace, collapses `+` line continuations, validates TLV structure, and
/// returns the canonical lowercase `lno1…` string.
pub fn canonicalize_bolt12_offer(input: &str) -> Result<String, &'static str> {
    let _ = decode_bolt12_offer(input)?;
    Ok(strip_bolt12_continuations(input.trim()).to_ascii_lowercase())
}

/// Validate and canonicalize a Bitcoin mainnet BOLT12 offer (`lno1…`).
pub fn canonicalize_mainnet_bolt12_offer(input: &str) -> Result<String, &'static str> {
    let _ = decode_mainnet_bolt12_offer(input)?;
    Ok(strip_bolt12_continuations(input.trim()).to_ascii_lowercase())
}

/// Resolve a BIP-321 `amount=` (in millisatoshis) against a decoded BOLT12 offer.
///
/// - Forwards `bip321_amount_msat` into amountless BTC `lno=` offers.
/// - Rejects zero `bip321_amount_msat`.
/// - Rejects conflicting fixed `offer.amount_msat` vs `bip321_amount_msat`.
/// - Rejects forwarding a BTC `amount=` into a fiat-denominated BOLT12 offer.
pub fn resolve_bip321_bolt12_amount(
    bip321_amount_msat: Option<u64>,
    offer: &Bolt12OfferSummary,
) -> Result<Option<u64>, String> {
    if bip321_amount_msat == Some(0) {
        return Err("BIP-321 amount must be greater than zero".to_string());
    }
    match (bip321_amount_msat, offer.amount_msat) {
        (Some(uri_msat), Some(offer_msat)) if uri_msat != offer_msat => Err(format!(
            "BIP-321 amount ({uri_msat} msat) conflicts with fixed BOLT12 offer amount ({offer_msat} msat)"
        )),
        (Some(_), Some(offer_msat)) | (None, Some(offer_msat)) => Ok(Some(offer_msat)),
        (Some(_), None) if offer.currency.is_some() => Err(
            "Cannot apply BIP-321 BTC amount to a fiat-denominated BOLT12 offer".to_string(),
        ),
        (Some(uri_msat), None) => Ok(Some(uri_msat)),
        (None, None) => Ok(None),
    }
}

/// Classify the amount of a `lno1…` BOLT12 offer without requiring `cdk` or `lightning`.
pub fn classify_bolt12_amount(input: &str) -> Bolt12Amount {
    let lower = input.trim().to_ascii_lowercase();
    if !lower.starts_with("lno1") {
        return Bolt12Amount::Undecodable;
    }
    match decode_bolt12_offer(&lower) {
        Ok(summary) => match summary.amount_msat {
            Some(msat) => Bolt12Amount::Fixed(msat),
            None => Bolt12Amount::Amountless,
        },
        Err(_) => Bolt12Amount::Undecodable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXED_AMOUNT_OFFER: &str =
        "lno1pqpzwyq2p32x2um5ypmx2cm5dae8x93pqthvwfzadd7jejes8q9lhc4rvjxd022zv5l44g6qah82ru5rdpnpj";
    const AMOUNTLESS_OFFER: &str =
        "lno1pgx9getnwss8vetrw3hhyuckyypwa3eyt44h6txtxquqh7lz5djge4afgfjn7k4rgrkuag0jsd5xvxg";
    const FIAT_OFFER: &str =
        "lno1qcp4256ypqpzwyq2p32x2um5ypmx2cm5dae8x93pqthvwfzadd7jejes8q9lhc4rvjxd022zv5l44g6qah82ru5rdpnpj";

    #[test]
    fn decodes_official_bolt12_offer_vectors() {
        let fixed = decode_bolt12_offer(FIXED_AMOUNT_OFFER).expect("fixed offer");
        assert!(fixed.amount_msat.is_some());
        assert_eq!(fixed.currency, None);
        assert!(matches!(classify_bolt12_amount(FIXED_AMOUNT_OFFER), Bolt12Amount::Fixed(_)));

        let amountless = decode_bolt12_offer(AMOUNTLESS_OFFER).expect("amountless offer");
        assert_eq!(amountless.amount_msat, None);
        assert_eq!(amountless.currency, None);
        assert_eq!(classify_bolt12_amount(AMOUNTLESS_OFFER), Bolt12Amount::Amountless);

        let fiat = decode_bolt12_offer(FIAT_OFFER).expect("fiat offer");
        assert_eq!(fiat.amount_msat, None);
        assert!(fiat.currency.is_some());
        assert_eq!(classify_bolt12_amount(FIAT_OFFER), Bolt12Amount::Amountless);
    }

    #[test]
    fn rejects_malformed_bolt12_offers() {
        assert!(decode_bolt12_offer("lno1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqq").is_err());
        assert!(decode_bolt12_offer("lno1'; alert('xss')").is_err());
        assert_eq!(
            classify_bolt12_amount("lno1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqq"),
            Bolt12Amount::Undecodable
        );
        assert_eq!(classify_bolt12_amount("lnbcrt100u1p…"), Bolt12Amount::Undecodable);
    }

    #[test]
    fn bolt12_tlv_length_overflow_does_not_panic() {
        // TLV type 4 (offer_metadata), BigSize 0xff + u64::MAX length -> must return Err, never panic.
        let mut payload = vec![0x04, 0xff];
        payload.extend_from_slice(&u64::MAX.to_be_bytes());
        // Encode as no-checksum bech32 (`lno1...`) using 5-bit groups.
        let mut bits = 0u32;
        let mut acc = 0u32;
        let mut encoded = String::from("lno1");
        const CHARSET: &[u8] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";
        for &b in &payload {
            acc = (acc << 8) | u32::from(b);
            bits += 8;
            while bits >= 5 {
                bits -= 5;
                encoded.push(CHARSET[((acc >> bits) & 31) as usize] as char);
            }
        }
        if bits > 0 {
            encoded.push(CHARSET[((acc << (5 - bits)) & 31) as usize] as char);
        }
        assert!(decode_bolt12_offer(&encoded).is_err());
    }

    #[test]
    fn bolt12_decodes_offer_chains_quantity_max_and_enforces_mainnet() {
        fn encode_lno(payload: &[u8]) -> String {
            let mut bits = 0u32;
            let mut acc = 0u32;
            let mut encoded = String::from("lno1");
            const CHARSET: &[u8] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";
            for &b in payload {
                acc = (acc << 8) | u32::from(b);
                bits += 8;
                while bits >= 5 {
                    bits -= 5;
                    encoded.push(CHARSET[((acc >> bits) & 31) as usize] as char);
                }
            }
            if bits > 0 {
                encoded.push(CHARSET[((acc << (5 - bits)) & 31) as usize] as char);
            }
            encoded
        }

        // Valid compressed secp256k1 generator point G
        let pk_g: [u8; 33] = [
            0x02, 0x79, 0xbe, 0x66, 0x7e, 0xf9, 0xdc, 0xbb, 0xac, 0x55, 0xa0, 0x62, 0x95, 0xce,
            0x87, 0x0b, 0x07, 0x02, 0x9b, 0xfc, 0xdb, 0x2d, 0xce, 0x28, 0xd9, 0x59, 0xf2, 0x81,
            0x5b, 0x16, 0xf8, 0x17, 0x98,
        ];
        // Testnet3 chain hash (non-mainnet)
        let testnet_chain = [0x43u8; 32];

        let mut testnet_tlv = vec![2, 32];
        testnet_tlv.extend_from_slice(&testnet_chain);
        testnet_tlv.extend_from_slice(&[14, 2, 0x03, 0xe8]); // expiry = 1000 (canonical tu64)
        testnet_tlv.extend_from_slice(&[20, 1, 5]); // quantity_max = 5
        testnet_tlv.extend_from_slice(&[22, 33]);
        testnet_tlv.extend_from_slice(&pk_g);

        let testnet_lno = encode_lno(&testnet_tlv);
        let decoded = decode_bolt12_offer(&testnet_lno).expect("decodes testnet offer");
        assert!(!decoded.supports_mainnet());
        assert_eq!(decoded.quantity_max, Some(5));
        assert!(decoded.is_expired_at(1000));
        assert!(!decoded.is_expired_at(999));
        assert!(decode_mainnet_bolt12_offer(&testnet_lno).is_err());

        let mut mainnet_tlv = vec![2, 32];
        mainnet_tlv.extend_from_slice(&BITCOIN_MAINNET_CHAIN_HASH);
        mainnet_tlv.extend_from_slice(&[22, 33]);
        mainnet_tlv.extend_from_slice(&pk_g);
        let mainnet_lno = encode_lno(&mainnet_tlv);
        let ok_main = decode_mainnet_bolt12_offer(&mainnet_lno).expect("accepts mainnet offer");
        assert!(ok_main.supports_mainnet());
        assert_eq!(ok_main.issuer_id, Some(pk_g));
    }

    #[test]
    fn bigsize_and_tu64_and_bech32_roundtrip() {
        for &v in &[
            0u64,
            1,
            0xfc,
            0xfd,
            0xffff,
            0x1_0000,
            0xffff_ffff,
            0x1_0000_0000,
            u64::MAX,
        ] {
            let encoded = encode_bigsize(v);
            let mut pos = 0;
            assert_eq!(read_bigsize(&encoded, &mut pos).unwrap(), v);
            assert_eq!(pos, encoded.len());

            let tu = encode_tu64(v);
            assert_eq!(read_tu64(&tu).unwrap(), v);
        }

        let payload = b"bolt12-bech32-payload-bytes";
        let encoded = encode_bolt12_bech32_with_hrp("lnp", payload);
        assert!(encoded.starts_with("lnp1"));
        assert_eq!(
            decode_bolt12_bech32_with_hrp(&encoded, "lnp").unwrap(),
            payload
        );
        assert!(decode_bolt12_bech32_with_hrp(&encoded, "lno").is_err());

        // Canonicalization collapses `+` line continuations and lowercases uppercase offers.
        let split_upper = format!(
            "{}+\n  {}",
            AMOUNTLESS_OFFER[..20].to_ascii_uppercase(),
            AMOUNTLESS_OFFER[20..].to_ascii_uppercase()
        );
        assert_eq!(
            canonicalize_mainnet_bolt12_offer(&split_upper).unwrap(),
            AMOUNTLESS_OFFER
        );
    }

    #[test]
    fn resolve_bip321_bolt12_amount_forwards_and_rejects_conflicts() {
        let amountless = decode_bolt12_offer(AMOUNTLESS_OFFER).unwrap();
        let fixed = decode_bolt12_offer(FIXED_AMOUNT_OFFER).unwrap();
        let fixed_msat = fixed.amount_msat.expect("fixed offer has msat");
        let fiat = decode_bolt12_offer(FIAT_OFFER).unwrap();

        // Amountless offer forwards BIP-321 amount=.
        assert_eq!(
            resolve_bip321_bolt12_amount(Some(21_000), &amountless).unwrap(),
            Some(21_000)
        );
        assert_eq!(resolve_bip321_bolt12_amount(None, &amountless).unwrap(), None);
        assert!(resolve_bip321_bolt12_amount(Some(0), &amountless).is_err());

        // Fixed offer accepts None or exact match, rejects any mismatch.
        assert_eq!(
            resolve_bip321_bolt12_amount(None, &fixed).unwrap(),
            Some(fixed_msat)
        );
        assert_eq!(
            resolve_bip321_bolt12_amount(Some(fixed_msat), &fixed).unwrap(),
            Some(fixed_msat)
        );
        assert!(resolve_bip321_bolt12_amount(Some(fixed_msat + 1000), &fixed).is_err());

        // Fiat-denominated offer rejects conflicting BTC amount=, accepts None.
        assert_eq!(resolve_bip321_bolt12_amount(None, &fiat).unwrap(), None);
        assert!(resolve_bip321_bolt12_amount(Some(10_000), &fiat).is_err());
    }

    #[test]
    fn parses_offer_paths_terminal_blinded_node_ids_and_rejects_malformed_paths() {
        use secp256k1::{Keypair, PublicKey, Secp256k1, SecretKey};

        fn pk_from_seed(seed: u8) -> [u8; 33] {
            let secp = Secp256k1::new();
            let sk = SecretKey::from_byte_array(&[seed; 32]).unwrap();
            let kp = Keypair::from_secret_key(&secp, &sk);
            PublicKey::from_keypair(&kp).serialize()
        }

        fn build_blinded_path(
            intro_scid: Option<(u8, u64)>,
            intro_pk: Option<[u8; 33]>,
            blinding_point: [u8; 33],
            hops: &[([u8; 33], &[u8])],
        ) -> Vec<u8> {
            let mut out = Vec::new();
            if let Some((dir, scid)) = intro_scid {
                out.push(dir);
                out.extend_from_slice(&scid.to_be_bytes());
            } else if let Some(pk) = intro_pk {
                out.extend_from_slice(&pk);
            }
            out.extend_from_slice(&blinding_point);
            out.push(hops.len() as u8);
            for (hop_pk, enc) in hops {
                out.extend_from_slice(hop_pk);
                out.extend_from_slice(&(enc.len() as u16).to_be_bytes());
                out.extend_from_slice(enc);
            }
            out
        }

        let intro_pk = pk_from_seed(0x01);
        let bp1 = pk_from_seed(0x02);
        let hop_mid = pk_from_seed(0x03);
        let term_1 = pk_from_seed(0x04);
        let bp2 = pk_from_seed(0x05);
        let term_2 = pk_from_seed(0x06);

        // Two paths: path 1 uses NodeId intro + 2 hops; path 2 uses directed SCID intro + 1 hop.
        let mut paths_bytes = build_blinded_path(
            None,
            Some(intro_pk),
            bp1,
            &[(hop_mid, &[0x11; 12]), (term_1, &[0x22; 16])],
        );
        paths_bytes.extend_from_slice(&build_blinded_path(
            Some((0x01, 0x000d_0001_0000_0001)),
            None,
            bp2,
            &[(term_2, &[0x33; 8])],
        ));

        let mut offer_tlv = Vec::new();
        offer_tlv.push(10);
        offer_tlv.push(7);
        offer_tlv.extend_from_slice(b"blinded");
        write_bigsize(16, &mut offer_tlv);
        write_bigsize(paths_bytes.len() as u64, &mut offer_tlv);
        offer_tlv.extend_from_slice(&paths_bytes);

        let lno = encode_bolt12_bech32_with_hrp("lno", &offer_tlv);
        let decoded = decode_mainnet_bolt12_offer(&lno).expect("valid blinded-path offer");
        assert!(decoded.has_paths);
        assert_eq!(decoded.issuer_id, None);
        assert_eq!(decoded.path_terminal_node_ids, vec![term_1, term_2]);

        // Malformed offer_paths cases MUST fail closed.
        // 1. Zero hops
        let zero_hops = build_blinded_path(None, Some(intro_pk), bp1, &[]);
        assert!(parse_offer_paths_terminal_node_ids(&zero_hops).is_err());

        // 2. Invalid intro node tag (0x04)
        let mut bad_tag = vec![0x04];
        bad_tag.extend_from_slice(&[0u8; 80]);
        assert!(parse_offer_paths_terminal_node_ids(&bad_tag).is_err());

        // 3. Truncated encrypted payload
        let mut truncated = build_blinded_path(None, Some(intro_pk), bp1, &[(term_1, &[0xaa; 10])]);
        truncated.pop();
        assert!(parse_offer_paths_terminal_node_ids(&truncated).is_err());

        // 4. Invalid secp256k1 point in hop blinded_node_id
        let mut invalid_point = [0x02; 33];
        invalid_point[1..].fill(0xff); // x >= field prime p, guaranteed invalid secp256k1 pubkey
        let bad_hop = build_blinded_path(None, Some(intro_pk), bp1, &[(invalid_point, &[0xbb; 4])]);
        assert!(parse_offer_paths_terminal_node_ids(&bad_hop).is_err());

        // 5. Trailing garbage byte after valid path
        let mut with_trailing = build_blinded_path(None, Some(intro_pk), bp1, &[(term_1, &[0xcc; 4])]);
        with_trailing.push(0x00);
        assert!(parse_offer_paths_terminal_node_ids(&with_trailing).is_err());
    }
}
