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
}

const BECH32_CHARSET: &[u8; 32] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";

fn decode_bech32_char(b: u8) -> Option<u8> {
    let lower = b.to_ascii_lowercase();
    BECH32_CHARSET.iter().position(|&c| c == lower).map(|i| i as u8)
}

/// Decode a BOLT12 unchecksummed bech32 string (`lno1…`) into raw TLV bytes.
///
/// Per BOLT12:
/// - Must be all lowercase or all uppercase (no mixed case).
/// - Supports `+` followed by optional whitespace to split long offers.
/// - HRP must be `"lno"`.
/// - No 6-character bech32 checksum is present; trailing bits < 5 must be zero.
fn decode_bolt12_bech32(input: &str) -> Result<Vec<u8>, &'static str> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("empty BOLT12 string");
    }

    // Collapse BOLT12 `+` line-continuation markers (`+<optional whitespace>`).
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

    let has_lower = cleaned.bytes().any(|b| b.is_ascii_lowercase());
    let has_upper = cleaned.bytes().any(|b| b.is_ascii_uppercase());
    if has_lower && has_upper {
        return Err("mixed case in BOLT12 string");
    }

    let sep = cleaned.rfind('1').ok_or("missing bech32 separator")?;
    let hrp = &cleaned[..sep];
    if !hrp.eq_ignore_ascii_case("lno") {
        return Err("invalid BOLT12 offer HRP (expected lno)");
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

fn read_bigsize(bytes: &[u8], pos: &mut usize) -> Result<u64, &'static str> {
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

/// Decode BOLT12 `tu64` (`HighZeroBytesDroppedBigSize`): 0..=8 big-endian bytes,
/// with no leading zero bytes.
fn decode_tu64(val: &[u8]) -> Result<u64, &'static str> {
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
    let mut has_paths = false;
    let mut has_issuer_id = false;
    let mut has_chains = false;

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
                has_chains = true;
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
                // offer_paths: non-empty blinded message paths
                if val.is_empty() {
                    return Err("empty offer_paths");
                }
                has_paths = true;
            }
            18 => {
                // offer_issuer: UTF-8 string
                std::str::from_utf8(val).map_err(|_| "invalid UTF-8 in offer_issuer")?;
            }
            20 => {
                // offer_quantity_max: tu64
                let _ = decode_tu64(val)?;
            }
            22 => {
                // offer_issuer_id: valid 33-byte compressed secp256k1 pubkey
                if val.len() != 33 || secp256k1::PublicKey::from_slice(val).is_err() {
                    return Err("invalid offer_issuer_id pubkey");
                }
                has_issuer_id = true;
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
    if !has_issuer_id && !has_paths {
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
    let _ = has_chains;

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
    })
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
}
