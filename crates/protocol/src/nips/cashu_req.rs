//! Pure-Rust Cashu NUT-18 (`creqA…` CBOR+base64) & NUT-26 (`creqb1…` bech32m TLV)
//! Payment Request encoder/decoder, plus a zero-dependency minimal CBOR codec
//! shared with offline Cashu V4 (`cashuB`) token parsing.
//!
//! Keeps `ciborium`, `cashu`, and `cdk` completely out of the main Web WASM binary.

use std::fmt;
use std::str::FromStr;

use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig, URL_SAFE};
use base64::engine::DecodePaddingMode;
use base64::{alphabet, Engine as _};
use bech32::primitives::decode::CheckedHrpstring;
use bech32::{Bech32m, Hrp};
use nostr::nips::nip19::{FromBech32, Nip19Profile, ToBech32};
use nostr::types::url::RelayUrl;
use nostr::key::PublicKey as NostrPublicKey;
use serde::{Deserialize, Serialize};

pub const CREQ_A_PREFIX: &str = "creqA";
pub const CREQ_B_HRP: &str = "creqb";

// ============================================================================
// Minimal Pure-Rust CBOR Codec (RFC 8949 subset: uint, nint, bytes, text, array, map, bool, null)
// ============================================================================

/// Minimal RFC 8949 CBOR value sufficient for NUT-18 payment requests and Cashu V4 tokens.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CborValue {
    Unsigned(u64),
    Negative(i128),
    Bytes(Vec<u8>),
    Text(String),
    Array(Vec<CborValue>),
    Map(Vec<(CborValue, CborValue)>),
    Bool(bool),
    /// IEEE 754 floating-point value stored as canonical `f64::to_bits()` so `CborValue`
    /// keeps `Eq` while never collapsing floats into `Null`.
    Float(u64),
    /// Non-boolean, non-null CBOR simple value (e.g. `23` = undefined, or 1-byte `32..=255`).
    Simple(u8),
    Null,
}

impl CborValue {
    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Unsigned(v) => Some(*v),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Float(bits) => Some(f64::from_bits(*bits)),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Text(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Self::Bytes(b) => Some(b.as_slice()),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[CborValue]> {
        match self {
            Self::Array(a) => Some(a.as_slice()),
            _ => None,
        }
    }

    pub fn as_map(&self) -> Option<&[(CborValue, CborValue)]> {
        match self {
            Self::Map(m) => Some(m.as_slice()),
            _ => None,
        }
    }

    pub fn map_get_str(&self, key: &str) -> Option<&CborValue> {
        self.as_map()?
            .iter()
            .find(|(k, _)| k.as_str() == Some(key))
            .map(|(_, v)| v)
    }
}

const MAX_CBOR_DEPTH: usize = 32;
const MAX_CBOR_NODES: usize = 4_096;
const MAX_CBOR_BYTES: usize = 256 * 1024;
const MAX_CBOR_ITEMS: usize = 4_096;
const MAX_CREQ_ENCODED_LEN: usize = 64 * 1024;

struct CborDecodeBudget {
    remaining_nodes: usize,
    remaining_bytes: usize,
}

impl CborDecodeBudget {
    fn new() -> Self {
        Self {
            remaining_nodes: MAX_CBOR_NODES,
            remaining_bytes: MAX_CBOR_BYTES,
        }
    }

    fn take_node(&mut self) -> Result<(), String> {
        if self.remaining_nodes == 0 {
            return Err("CBOR: maximum decoded node budget exceeded".into());
        }
        self.remaining_nodes -= 1;
        Ok(())
    }

    fn take_bytes(&mut self, n: usize) -> Result<(), String> {
        if n > self.remaining_bytes {
            return Err("CBOR: maximum decoded byte budget exceeded".into());
        }
        self.remaining_bytes -= n;
        Ok(())
    }
}

pub fn cbor_decode(bytes: &[u8]) -> Result<CborValue, String> {
    if bytes.len() > MAX_CBOR_BYTES {
        return Err("CBOR: input exceeds maximum byte budget".into());
    }
    let mut pos = 0usize;
    let mut budget = CborDecodeBudget::new();
    let val = cbor_decode_value(bytes, &mut pos, 0, &mut budget)?;
    if pos != bytes.len() {
        return Err("CBOR: trailing bytes after root value".into());
    }
    Ok(val)
}

fn read_cbor_arg(bytes: &[u8], pos: &mut usize, ai: u8) -> Result<u64, String> {
    match ai {
        0..=23 => Ok(u64::from(ai)),
        24 => {
            let b = *bytes.get(*pos).ok_or("CBOR: unexpected EOF in u8 arg")?;
            *pos += 1;
            Ok(u64::from(b))
        }
        25 => {
            if *pos + 2 > bytes.len() {
                return Err("CBOR: unexpected EOF in u16 arg".into());
            }
            let v = u16::from_be_bytes([bytes[*pos], bytes[*pos + 1]]);
            *pos += 2;
            Ok(u64::from(v))
        }
        26 => {
            if *pos + 4 > bytes.len() {
                return Err("CBOR: unexpected EOF in u32 arg".into());
            }
            let v = u32::from_be_bytes([
                bytes[*pos],
                bytes[*pos + 1],
                bytes[*pos + 2],
                bytes[*pos + 3],
            ]);
            *pos += 4;
            Ok(u64::from(v))
        }
        27 => {
            if *pos + 8 > bytes.len() {
                return Err("CBOR: unexpected EOF in u64 arg".into());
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
            Ok(v)
        }
        _ => Err(format!("CBOR: unsupported additional info {ai}")),
    }
}

fn cbor_decode_value(
    bytes: &[u8],
    pos: &mut usize,
    depth: usize,
    budget: &mut CborDecodeBudget,
) -> Result<CborValue, String> {
    if depth > MAX_CBOR_DEPTH {
        return Err("CBOR: maximum nesting depth exceeded".into());
    }
    budget.take_node()?;
    let head = *bytes.get(*pos).ok_or("CBOR: unexpected EOF")?;
    *pos += 1;
    let major = head >> 5;
    let ai = head & 0x1f;

    match major {
        0 => Ok(CborValue::Unsigned(read_cbor_arg(bytes, pos, ai)?)),
        1 => {
            let arg = read_cbor_arg(bytes, pos, ai)?;
            Ok(CborValue::Negative(-1i128 - i128::from(arg)))
        }
        2 => {
            if ai == 31 {
                // Indefinite-length byte string (RFC 8949 §3.2.3: definite byte chunks only)
                let mut out = Vec::new();
                while *pos < bytes.len() && bytes[*pos] != 0xff {
                    let chunk_head = bytes[*pos];
                    if (chunk_head >> 5) != 2 || (chunk_head & 0x1f) == 31 {
                        return Err("CBOR: non-definite byte chunk in indefinite byte string".into());
                    }
                    match cbor_decode_value(bytes, pos, depth + 1, budget)? {
                        CborValue::Bytes(chunk) => out.extend_from_slice(&chunk),
                        _ => return Err("CBOR: non-byte chunk in indefinite byte string".into()),
                    }
                }
                if bytes.get(*pos) != Some(&0xff) {
                    return Err("CBOR: unterminated indefinite byte string".into());
                }
                *pos += 1;
                Ok(CborValue::Bytes(out))
            } else {
                let len = usize::try_from(read_cbor_arg(bytes, pos, ai)?)
                    .map_err(|_| "CBOR: byte string length overflow")?;
                budget.take_bytes(len)?;
                let end = pos
                    .checked_add(len)
                    .filter(|&e| e <= bytes.len())
                    .ok_or_else(|| "CBOR: truncated byte string".to_string())?;
                let out = bytes[*pos..end].to_vec();
                *pos = end;
                Ok(CborValue::Bytes(out))
            }
        }
        3 => {
            if ai == 31 {
                let mut out = String::new();
                while *pos < bytes.len() && bytes[*pos] != 0xff {
                    let chunk_head = bytes[*pos];
                    if (chunk_head >> 5) != 3 || (chunk_head & 0x1f) == 31 {
                        return Err("CBOR: non-definite text chunk in indefinite text string".into());
                    }
                    match cbor_decode_value(bytes, pos, depth + 1, budget)? {
                        CborValue::Text(chunk) => out.push_str(&chunk),
                        _ => return Err("CBOR: non-text chunk in indefinite text string".into()),
                    }
                }
                if bytes.get(*pos) != Some(&0xff) {
                    return Err("CBOR: unterminated indefinite text string".into());
                }
                *pos += 1;
                Ok(CborValue::Text(out))
            } else {
                let len = usize::try_from(read_cbor_arg(bytes, pos, ai)?)
                    .map_err(|_| "CBOR: text string length overflow")?;
                budget.take_bytes(len)?;
                let end = pos
                    .checked_add(len)
                    .filter(|&e| e <= bytes.len())
                    .ok_or_else(|| "CBOR: truncated text string".to_string())?;
                let s = std::str::from_utf8(&bytes[*pos..end])
                    .map_err(|_| "CBOR: invalid UTF-8")?
                    .to_string();
                *pos = end;
                Ok(CborValue::Text(s))
            }
        }
        4 => {
            if ai == 31 {
                let mut items = Vec::new();
                while *pos < bytes.len() && bytes[*pos] != 0xff {
                    if items.len() >= MAX_CBOR_ITEMS {
                        return Err("CBOR: array exceeds item limit".into());
                    }
                    items.push(cbor_decode_value(bytes, pos, depth + 1, budget)?);
                }
                if bytes.get(*pos) != Some(&0xff) {
                    return Err("CBOR: unterminated indefinite array".into());
                }
                *pos += 1;
                Ok(CborValue::Array(items))
            } else {
                let len = usize::try_from(read_cbor_arg(bytes, pos, ai)?)
                    .map_err(|_| "CBOR: array length overflow")?;
                if len > MAX_CBOR_ITEMS || len > budget.remaining_nodes {
                    return Err("CBOR: array exceeds item limit".into());
                }
                let mut items = Vec::with_capacity(len.min(256));
                for _ in 0..len {
                    items.push(cbor_decode_value(bytes, pos, depth + 1, budget)?);
                }
                Ok(CborValue::Array(items))
            }
        }
        5 => {
            if ai == 31 {
                let mut pairs: Vec<(CborValue, CborValue)> = Vec::new();
                let mut seen_keys: std::collections::HashSet<CborValue> =
                    std::collections::HashSet::new();
                while *pos < bytes.len() && bytes[*pos] != 0xff {
                    if pairs.len() >= MAX_CBOR_ITEMS {
                        return Err("CBOR: map exceeds item limit".into());
                    }
                    let k = cbor_decode_value(bytes, pos, depth + 1, budget)?;
                    if !seen_keys.insert(k.clone()) {
                        return Err("CBOR: duplicate map key".into());
                    }
                    let v = cbor_decode_value(bytes, pos, depth + 1, budget)?;
                    pairs.push((k, v));
                }
                if bytes.get(*pos) != Some(&0xff) {
                    return Err("CBOR: unterminated indefinite map".into());
                }
                *pos += 1;
                Ok(CborValue::Map(pairs))
            } else {
                let len = usize::try_from(read_cbor_arg(bytes, pos, ai)?)
                    .map_err(|_| "CBOR: map length overflow")?;
                if len > MAX_CBOR_ITEMS || len.saturating_mul(2) > budget.remaining_nodes {
                    return Err("CBOR: map exceeds item limit".into());
                }
                let mut pairs: Vec<(CborValue, CborValue)> = Vec::with_capacity(len.min(64));
                let mut seen_keys: std::collections::HashSet<CborValue> =
                    std::collections::HashSet::with_capacity(len.min(64));
                for _ in 0..len {
                    let k = cbor_decode_value(bytes, pos, depth + 1, budget)?;
                    if !seen_keys.insert(k.clone()) {
                        return Err("CBOR: duplicate map key".into());
                    }
                    let v = cbor_decode_value(bytes, pos, depth + 1, budget)?;
                    pairs.push((k, v));
                }
                Ok(CborValue::Map(pairs))
            }
        }
        6 => {
            // Semantic tag: consume tag number and unwrap inner item under the same budget
            let _tag = read_cbor_arg(bytes, pos, ai)?;
            cbor_decode_value(bytes, pos, depth + 1, budget)
        }
        7 => match ai {
            20 => Ok(CborValue::Bool(false)),
            21 => Ok(CborValue::Bool(true)),
            22 => Ok(CborValue::Null),
            23 => Ok(CborValue::Simple(23)),
            24 => {
                // RFC 8949 §3.3: 1-byte simple value (values < 32 are ill-formed).
                let b = *bytes.get(*pos).ok_or("CBOR: EOF")?;
                *pos += 1;
                if b < 32 {
                    return Err(format!("CBOR: ill-formed 1-byte simple value {b}"));
                }
                Ok(CborValue::Simple(b))
            }
            25 => {
                if *pos + 2 > bytes.len() {
                    return Err("CBOR: EOF".into());
                }
                let raw = u16::from_be_bytes([bytes[*pos], bytes[*pos + 1]]);
                *pos += 2;
                Ok(CborValue::Float(decode_cbor_f16(raw).to_bits()))
            }
            26 => {
                if *pos + 4 > bytes.len() {
                    return Err("CBOR: EOF".into());
                }
                let val = f32::from_be_bytes([
                    bytes[*pos],
                    bytes[*pos + 1],
                    bytes[*pos + 2],
                    bytes[*pos + 3],
                ]);
                *pos += 4;
                Ok(CborValue::Float(f64::from(val).to_bits()))
            }
            27 => {
                if *pos + 8 > bytes.len() {
                    return Err("CBOR: EOF".into());
                }
                let val = f64::from_be_bytes([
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
                Ok(CborValue::Float(val.to_bits()))
            }
            _ => Err(format!("CBOR: unsupported simple value {ai}")),
        },
        _ => Err("CBOR: invalid major type".into()),
    }
}

fn decode_cbor_f16(bits: u16) -> f64 {
    let sign = if (bits & 0x8000) != 0 { -1.0 } else { 1.0 };
    let exp = ((bits >> 10) & 0x1f) as i32;
    let mant = (bits & 0x03ff) as u64;
    if exp == 0 {
        if mant == 0 {
            if sign < 0.0 { -0.0 } else { 0.0 }
        } else {
            sign * (mant as f64) * 2.0_f64.powi(-24)
        }
    } else if exp == 31 {
        if mant == 0 {
            sign * f64::INFINITY
        } else {
            f64::NAN
        }
    } else {
        sign * (1.0 + (mant as f64) / 1024.0) * 2.0_f64.powi(exp - 15)
    }
}

pub fn cbor_encode_head(out: &mut Vec<u8>, major: u8, val: u64) {
    let prefix = major << 5;
    if val <= 23 {
        out.push(prefix | (val as u8));
    } else if val <= u64::from(u8::MAX) {
        out.push(prefix | 24);
        out.push(val as u8);
    } else if val <= u64::from(u16::MAX) {
        out.push(prefix | 25);
        out.extend_from_slice(&(val as u16).to_be_bytes());
    } else if val <= u64::from(u32::MAX) {
        out.push(prefix | 26);
        out.extend_from_slice(&(val as u32).to_be_bytes());
    } else {
        out.push(prefix | 27);
        out.extend_from_slice(&val.to_be_bytes());
    }
}

pub fn cbor_encode(val: &CborValue, out: &mut Vec<u8>) {
    match val {
        CborValue::Unsigned(n) => cbor_encode_head(out, 0, *n),
        CborValue::Negative(n) => {
            let arg = (-1i128 - *n).max(0) as u64;
            cbor_encode_head(out, 1, arg);
        }
        CborValue::Bytes(b) => {
            cbor_encode_head(out, 2, b.len() as u64);
            out.extend_from_slice(b);
        }
        CborValue::Text(s) => {
            cbor_encode_head(out, 3, s.len() as u64);
            out.extend_from_slice(s.as_bytes());
        }
        CborValue::Array(items) => {
            cbor_encode_head(out, 4, items.len() as u64);
            for item in items {
                cbor_encode(item, out);
            }
        }
        CborValue::Map(pairs) => {
            cbor_encode_head(out, 5, pairs.len() as u64);
            for (k, v) in pairs {
                cbor_encode(k, out);
                cbor_encode(v, out);
            }
        }
        CborValue::Bool(false) => out.push(0xf4),
        CborValue::Bool(true) => out.push(0xf5),
        CborValue::Null => out.push(0xf6),
        CborValue::Float(bits) => {
            out.push(0xfb);
            out.extend_from_slice(&bits.to_be_bytes());
        }
        CborValue::Simple(v) => {
            if *v < 24 {
                out.push((7 << 5) | *v);
            } else {
                out.push(0xf8);
                out.push(*v);
            }
        }
    }
}

// ============================================================================
// NUT-18 / NUT-26 Payment Request Types
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CashuTransportType {
    #[serde(rename = "nostr")]
    Nostr,
    #[serde(rename = "post")]
    HttpPost,
}

impl fmt::Display for CashuTransportType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Nostr => f.write_str("nostr"),
            Self::HttpPost => f.write_str("post"),
        }
    }
}

impl FromStr for CashuTransportType {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "nostr" => Ok(Self::Nostr),
            "post" => Ok(Self::HttpPost),
            other => Err(format!("Unsupported transport type: {other}")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CashuTransport {
    #[serde(rename = "t")]
    pub _type: CashuTransportType,
    #[serde(rename = "a")]
    pub target: String,
    #[serde(rename = "g", default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CashuSupportedMethod {
    #[serde(rename = "mn")]
    pub method: String,
    #[serde(rename = "mf", default, skip_serializing_if = "Option::is_none")]
    pub fee: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CashuNut10SecretRequest {
    #[serde(rename = "k")]
    pub kind: String,
    #[serde(rename = "d")]
    pub data: String,
    #[serde(rename = "t", default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<Vec<String>>>,
}

/// Pure-Rust NUT-18 / NUT-26 Cashu Payment Request.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub struct CashuPaymentRequest {
    #[serde(rename = "i", default, skip_serializing_if = "Option::is_none")]
    pub payment_id: Option<String>,
    #[serde(rename = "a", default, skip_serializing_if = "Option::is_none")]
    pub amount: Option<u64>,
    #[serde(rename = "u", default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    #[serde(rename = "s", default, skip_serializing_if = "Option::is_none")]
    pub single_use: Option<bool>,
    #[serde(rename = "m", default, skip_serializing_if = "Vec::is_empty")]
    pub mints: Vec<String>,
    #[serde(rename = "mp", default, skip_serializing_if = "Option::is_none")]
    pub mint_preferred: Option<bool>,
    #[serde(rename = "sm", default, skip_serializing_if = "Vec::is_empty")]
    pub supported_methods: Vec<CashuSupportedMethod>,
    #[serde(rename = "d", default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(rename = "t", default, skip_serializing_if = "Vec::is_empty")]
    pub transports: Vec<CashuTransport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nut10: Option<CashuNut10SecretRequest>,
}

impl CashuPaymentRequest {
    /// Encode as NUT-18 `creqA…` (CBOR + URL-safe base64).
    pub fn to_creqa_string(&self) -> String {
        let mut pairs = Vec::new();
        if let Some(ref id) = self.payment_id {
            pairs.push((CborValue::Text("i".into()), CborValue::Text(id.clone())));
        }
        if let Some(amt) = self.amount {
            pairs.push((CborValue::Text("a".into()), CborValue::Unsigned(amt)));
        }
        if let Some(ref unit) = self.unit {
            pairs.push((CborValue::Text("u".into()), CborValue::Text(unit.clone())));
        }
        if let Some(single_use) = self.single_use {
            pairs.push((CborValue::Text("s".into()), CborValue::Bool(single_use)));
        }
        if !self.mints.is_empty() {
            pairs.push((
                CborValue::Text("m".into()),
                CborValue::Array(self.mints.iter().cloned().map(CborValue::Text).collect()),
            ));
        }
        if let Some(mp) = self.mint_preferred {
            pairs.push((CborValue::Text("mp".into()), CborValue::Bool(mp)));
        }
        if !self.supported_methods.is_empty() {
            let sm = self
                .supported_methods
                .iter()
                .map(|m| {
                    let mut mp = vec![(CborValue::Text("mn".into()), CborValue::Text(m.method.clone()))];
                    if let Some(fee) = m.fee {
                        mp.push((CborValue::Text("mf".into()), CborValue::Unsigned(fee)));
                    }
                    CborValue::Map(mp)
                })
                .collect();
            pairs.push((CborValue::Text("sm".into()), CborValue::Array(sm)));
        }
        if let Some(ref desc) = self.description {
            pairs.push((CborValue::Text("d".into()), CborValue::Text(desc.clone())));
        }
        if !self.transports.is_empty() {
            let ts = self
                .transports
                .iter()
                .map(|t| {
                    let mut tp = vec![
                        (
                            CborValue::Text("t".into()),
                            CborValue::Text(t._type.to_string()),
                        ),
                        (
                            CborValue::Text("a".into()),
                            CborValue::Text(t.target.clone()),
                        ),
                    ];
                    if !t.tags.is_empty() {
                        let tags = t
                            .tags
                            .iter()
                            .map(|row| {
                                CborValue::Array(row.iter().cloned().map(CborValue::Text).collect())
                            })
                            .collect();
                        tp.push((CborValue::Text("g".into()), CborValue::Array(tags)));
                    }
                    CborValue::Map(tp)
                })
                .collect();
            pairs.push((CborValue::Text("t".into()), CborValue::Array(ts)));
        }
        if let Some(ref nut10) = self.nut10 {
            let mut np = vec![
                (CborValue::Text("k".into()), CborValue::Text(nut10.kind.clone())),
                (CborValue::Text("d".into()), CborValue::Text(nut10.data.clone())),
            ];
            if let Some(ref tags) = nut10.tags {
                let ts = tags
                    .iter()
                    .map(|row| CborValue::Array(row.iter().cloned().map(CborValue::Text).collect()))
                    .collect();
                np.push((CborValue::Text("t".into()), CborValue::Array(ts)));
            }
            pairs.push((CborValue::Text("nut10".into()), CborValue::Map(np)));
        }

        let mut cbor = Vec::new();
        cbor_encode(&CborValue::Map(pairs), &mut cbor);
        format!("{CREQ_A_PREFIX}{}", URL_SAFE.encode(cbor))
    }

    /// Encode as NUT-26 `CREQB1…` uppercase bech32m TLV string.
    pub fn to_creqb_string(&self) -> Result<String, String> {
        let mut buf = Vec::new();
        if let Some(ref id) = self.payment_id {
            write_tlv(&mut buf, 0x01, id.as_bytes())?;
        }
        if let Some(amt) = self.amount {
            write_tlv(&mut buf, 0x02, &amt.to_be_bytes())?;
        }
        if let Some(ref unit) = self.unit {
            if unit.eq_ignore_ascii_case("sat") {
                write_tlv(&mut buf, 0x03, &[0])?;
            } else {
                write_tlv(&mut buf, 0x03, unit.as_bytes())?;
            }
        }
        if let Some(single_use) = self.single_use {
            write_tlv(&mut buf, 0x04, &[u8::from(single_use)])?;
        }
        for mint in &self.mints {
            write_tlv(&mut buf, 0x05, mint.as_bytes())?;
        }
        if let Some(ref desc) = self.description {
            write_tlv(&mut buf, 0x06, desc.as_bytes())?;
        }
        for t in &self.transports {
            let sub = encode_nut26_transport(t)?;
            write_tlv(&mut buf, 0x07, &sub)?;
        }
        if let Some(ref nut10) = self.nut10 {
            let sub = encode_nut26_nut10(nut10)?;
            write_tlv(&mut buf, 0x08, &sub)?;
        }
        if let Some(mp) = self.mint_preferred {
            write_tlv(&mut buf, 0x09, &[u8::from(mp)])?;
        }
        for sm in &self.supported_methods {
            let mut sub = Vec::new();
            write_tlv(&mut sub, 0x01, sm.method.as_bytes())?;
            if let Some(fee) = sm.fee {
                write_tlv(&mut sub, 0x02, &fee.to_be_bytes())?;
            }
            write_tlv(&mut buf, 0x0a, &sub)?;
        }
        let hrp = Hrp::parse(CREQ_B_HRP).map_err(|e| format!("Invalid HRP: {e}"))?;
        bech32::encode_upper::<Bech32m>(hrp, &buf).map_err(|e| format!("Bech32m encode failed: {e}"))
    }

    fn from_creqa_str(raw: &str) -> Result<Self, String> {
        if raw.len() > MAX_CREQ_ENCODED_LEN {
            return Err("creqA payment request exceeds maximum length".into());
        }
        let payload = raw
            .strip_prefix(CREQ_A_PREFIX)
            .ok_or("Missing creqA prefix")?;
        let cfg = GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent);
        let decoded = GeneralPurpose::new(&alphabet::URL_SAFE, cfg)
            .decode(payload)
            .or_else(|_| GeneralPurpose::new(&alphabet::STANDARD, cfg).decode(payload))
            .map_err(|e| format!("Invalid base64 in creqA: {e}"))?;
        let cbor = cbor_decode(&decoded)?;
        let Some(entries) = cbor.as_map() else {
            return Err("creqA CBOR root must be a map".into());
        };
        let mut req = Self::default();
        for (k, v) in entries {
            let Some(key) = k.as_str() else { continue };
            match key {
                "i" => match v {
                    CborValue::Null => {}
                    CborValue::Text(s) => req.payment_id = Some(s.clone()),
                    _ => return Err("creqA 'i' (payment_id) must be a string".into()),
                },
                "a" => match v {
                    CborValue::Null => {}
                    CborValue::Unsigned(n) => req.amount = Some(*n),
                    _ => return Err("creqA 'a' (amount) must be an unsigned integer".into()),
                },
                "u" => match v {
                    CborValue::Null => {}
                    CborValue::Text(s) => req.unit = Some(s.to_ascii_lowercase()),
                    _ => return Err("creqA 'u' (unit) must be a string".into()),
                },
                "s" => match v {
                    CborValue::Null => {}
                    CborValue::Bool(b) => req.single_use = Some(*b),
                    _ => return Err("creqA 's' (single_use) must be a boolean".into()),
                },
                "m" => match v {
                    CborValue::Null => {}
                    CborValue::Array(arr) => {
                        for item in arr {
                            let s = item.as_str().ok_or("creqA mint must be string")?;
                            req.mints.push(s.to_string());
                        }
                    }
                    _ => return Err("creqA 'm' (mints) must be an array".into()),
                },
                "mp" => match v {
                    CborValue::Null => {}
                    CborValue::Bool(b) => req.mint_preferred = Some(*b),
                    _ => return Err("creqA 'mp' (mint_preferred) must be a boolean".into()),
                },
                "sm" => match v {
                    CborValue::Null => {}
                    CborValue::Array(arr) => {
                        for item in arr {
                            if item.as_map().is_none() {
                                return Err("creqA supported_method entry must be a map".into());
                            }
                            let method = item
                                .map_get_str("mn")
                                .and_then(CborValue::as_str)
                                .ok_or("creqA supported_method missing mn")?
                                .to_string();
                            let fee = match item.map_get_str("mf") {
                                None | Some(CborValue::Null) => None,
                                Some(CborValue::Unsigned(f)) => Some(*f),
                                Some(_) => {
                                    return Err(
                                        "creqA supported_method 'mf' must be an unsigned integer"
                                            .into(),
                                    );
                                }
                            };
                            req.supported_methods.push(CashuSupportedMethod { method, fee });
                        }
                    }
                    _ => return Err("creqA 'sm' (supported_methods) must be an array".into()),
                },
                "d" => match v {
                    CborValue::Null => {}
                    CborValue::Text(s) => req.description = Some(s.clone()),
                    _ => return Err("creqA 'd' (description) must be a string".into()),
                },
                "t" => match v {
                    CborValue::Null => {}
                    CborValue::Array(arr) => {
                        for item in arr {
                            if item.as_map().is_none() {
                                return Err("creqA transport entry must be a map".into());
                            }
                            let t_str = item
                                .map_get_str("t")
                                .and_then(CborValue::as_str)
                                .ok_or("creqA transport missing t")?;
                            let _type = CashuTransportType::from_str(t_str)?;
                            let target = item
                                .map_get_str("a")
                                .and_then(CborValue::as_str)
                                .ok_or("creqA transport missing a")?
                                .to_string();
                            let mut tags = Vec::new();
                            match item.map_get_str("g") {
                                None | Some(CborValue::Null) => {}
                                Some(CborValue::Array(g_arr)) => {
                                    for row in g_arr {
                                        let cells = row
                                            .as_array()
                                            .ok_or("creqA transport tag row must be an array")?;
                                        let mut r = Vec::with_capacity(cells.len());
                                        for c in cells {
                                            let cs = c
                                                .as_str()
                                                .ok_or("creqA transport tag element must be a string")?;
                                            r.push(cs.to_string());
                                        }
                                        tags.push(r);
                                    }
                                }
                                Some(_) => {
                                    return Err("creqA transport 'g' must be an array".into());
                                }
                            }
                            req.transports.push(CashuTransport {
                                _type,
                                target,
                                tags,
                            });
                        }
                    }
                    _ => return Err("creqA 't' (transports) must be an array".into()),
                },
                "nut10" => match v {
                    CborValue::Null => {}
                    CborValue::Map(_) => {
                        let kind = v
                            .map_get_str("k")
                            .and_then(CborValue::as_str)
                            .ok_or("creqA nut10 missing k")?
                            .to_string();
                        let data = v
                            .map_get_str("d")
                            .and_then(CborValue::as_str)
                            .ok_or("creqA nut10 missing d")?
                            .to_string();
                        let tags = match v.map_get_str("t") {
                            None | Some(CborValue::Null) => None,
                            Some(CborValue::Array(arr)) => {
                                let mut parsed_rows = Vec::with_capacity(arr.len());
                                for row in arr {
                                    let cells = row
                                        .as_array()
                                        .ok_or("creqA nut10 tag row must be an array")?;
                                    let mut parsed_cells = Vec::with_capacity(cells.len());
                                    for cell in cells {
                                        let s = cell
                                            .as_str()
                                            .ok_or("creqA nut10 tag element must be a string")?;
                                        parsed_cells.push(s.to_string());
                                    }
                                    parsed_rows.push(parsed_cells);
                                }
                                Some(parsed_rows)
                            }
                            Some(_) => {
                                return Err("creqA nut10 't' must be an array".into());
                            }
                        };
                        req.nut10 = Some(CashuNut10SecretRequest { kind, data, tags });
                    }
                    _ => return Err("creqA 'nut10' must be a map".into()),
                },
                "nutroot" => match v {
                    CborValue::Null => {}
                    _ => {
                        return Err(
                            "Unsupported NUT-18 'nutroot' (v3 spending condition) in payment request"
                                .into(),
                        );
                    }
                },
                _ => {}
            }
        }
        Ok(req)
    }

    fn from_creqb_str(raw: &str) -> Result<Self, String> {
        if raw.len() > MAX_CREQ_ENCODED_LEN {
            return Err("creqb payment request exceeds maximum length".into());
        }
        let checked = CheckedHrpstring::new::<Bech32m>(raw)
            .map_err(|e| format!("Invalid bech32m creqb: {e}"))?;
        let hrp = checked.hrp();
        if !hrp.as_str().eq_ignore_ascii_case(CREQ_B_HRP) {
            return Err("Invalid creqb HRP".into());
        }
        checked
            .validate_segwit_padding()
            .map_err(|e| format!("Invalid bech32m padding in creqb: {e}"))?;
        let data: Vec<u8> = checked.byte_iter().collect();
        let mut pos = 0usize;
        let mut req = Self::default();
        while let Some((tag, value)) = read_tlv(&data, &mut pos)? {
            match tag {
                0x01 => {
                    if req.payment_id.is_some() {
                        return Err("Duplicate creqb id".into());
                    }
                    req.payment_id =
                        Some(String::from_utf8(value).map_err(|_| "Invalid UTF-8 in creqb id")?);
                }
                0x02 => {
                    if req.amount.is_some() || value.len() != 8 {
                        return Err("Invalid creqb amount".into());
                    }
                    req.amount = Some(u64::from_be_bytes(
                        value.try_into().map_err(|_| "Invalid amount bytes")?,
                    ));
                }
                0x03 => {
                    if req.unit.is_some() {
                        return Err("Duplicate creqb unit".into());
                    }
                    if value.len() == 1 && value[0] == 0 {
                        req.unit = Some("sat".to_string());
                    } else {
                        let s =
                            String::from_utf8(value).map_err(|_| "Invalid UTF-8 in creqb unit")?;
                        req.unit = Some(s.to_ascii_lowercase());
                    }
                }
                0x04 => {
                    if req.single_use.is_some() || value.len() != 1 {
                        return Err("Invalid creqb single_use".into());
                    }
                    req.single_use = match value[0] {
                        0 => Some(false),
                        1 => Some(true),
                        _ => return Err("Invalid creqb single_use value".into()),
                    };
                }
                0x05 => {
                    let s = String::from_utf8(value).map_err(|_| "Invalid UTF-8 in creqb mint")?;
                    url::Url::parse(&s).map_err(|_| "Invalid mint URL in creqb")?;
                    req.mints.push(s);
                }
                0x06 => {
                    if req.description.is_some() {
                        return Err("Duplicate creqb description".into());
                    }
                    req.description = Some(
                        String::from_utf8(value)
                            .map_err(|_| "Invalid UTF-8 in creqb description")?,
                    );
                }
                0x07 => {
                    req.transports.push(decode_nut26_transport(&value)?);
                }
                0x08 => {
                    if req.nut10.is_some() {
                        return Err("Duplicate creqb nut10".into());
                    }
                    req.nut10 = Some(decode_nut26_nut10(&value)?);
                }
                0x09 => {
                    if req.mint_preferred.is_some() || value.len() != 1 {
                        return Err("Invalid creqb mint_preferred".into());
                    }
                    req.mint_preferred = match value[0] {
                        0 => Some(false),
                        1 => Some(true),
                        _ => return Err("Invalid creqb mint_preferred value".into()),
                    };
                }
                0x0a => {
                    req.supported_methods
                        .push(decode_nut26_supported_method(&value)?);
                }
                0x0b => {
                    return Err(
                        "Unsupported NUT-26 TLV tag 0x0b ('nutroot' v3 spending condition) in payment request"
                            .into(),
                    );
                }
                _ => {}
            }
        }
        Ok(req)
    }
}

impl fmt::Display for CashuPaymentRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_creqa_string())
    }
}

impl FromStr for CashuPaymentRequest {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let trimmed = s.trim();
        if trimmed.starts_with(CREQ_A_PREFIX) {
            Self::from_creqa_str(trimmed)
        } else if trimmed
            .get(..6)
            .is_some_and(|p| p.eq_ignore_ascii_case("creqb1"))
        {
            Self::from_creqb_str(trimmed)
        } else {
            Err("Invalid Cashu payment request prefix (expected creqA or creqb1)".into())
        }
    }
}

fn read_tlv(data: &[u8], pos: &mut usize) -> Result<Option<(u8, Vec<u8>)>, String> {
    if *pos == data.len() {
        return Ok(None);
    }
    let header_end = pos
        .checked_add(3)
        .filter(|&e| e <= data.len())
        .ok_or_else(|| "Truncated NUT-26 TLV header".to_string())?;
    let tag = data[*pos];
    let len = u16::from_be_bytes([data[*pos + 1], data[*pos + 2]]) as usize;
    *pos = header_end;
    let end = pos
        .checked_add(len)
        .filter(|&e| e <= data.len())
        .ok_or_else(|| "Truncated NUT-26 TLV value".to_string())?;
    let val = data[*pos..end].to_vec();
    *pos = end;
    Ok(Some((tag, val)))
}

fn write_tlv(out: &mut Vec<u8>, tag: u8, value: &[u8]) -> Result<(), String> {
    let len = u16::try_from(value.len()).map_err(|_| "NUT-26 TLV value exceeds u16")?;
    out.push(tag);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(value);
    Ok(())
}

fn decode_tag_tuple(bytes: &[u8]) -> Result<(String, Vec<String>), String> {
    if bytes.is_empty() {
        return Err("Empty NUT-26 tag tuple".into());
    }
    let key_len = bytes[0] as usize;
    let key_end = 1usize
        .checked_add(key_len)
        .filter(|&e| e <= bytes.len())
        .ok_or_else(|| "Truncated NUT-26 tag key".to_string())?;
    let key = String::from_utf8(bytes[1..key_end].to_vec())
        .map_err(|_| "Invalid UTF-8 in tag key")?;
    let mut values = Vec::new();
    let mut pos = key_end;
    while pos < bytes.len() {
        let vlen = bytes[pos] as usize;
        pos += 1;
        let end = pos
            .checked_add(vlen)
            .filter(|&e| e <= bytes.len())
            .ok_or_else(|| "Truncated NUT-26 tag value".to_string())?;
        values.push(
            String::from_utf8(bytes[pos..end].to_vec())
                .map_err(|_| "Invalid UTF-8 in tag value")?,
        );
        pos = end;
    }
    Ok((key, values))
}

fn encode_tag_tuple(tag: &[String]) -> Result<Vec<u8>, String> {
    if tag.is_empty() {
        return Err("Empty tag tuple".into());
    }
    let mut bytes = Vec::new();
    for part in tag {
        let len = u8::try_from(part.len()).map_err(|_| "Tag element exceeds 255 bytes")?;
        bytes.push(len);
        bytes.extend_from_slice(part.as_bytes());
    }
    Ok(bytes)
}

fn decode_nut26_transport(bytes: &[u8]) -> Result<CashuTransport, String> {
    let mut pos = 0usize;
    let mut kind: Option<u8> = None;
    let mut raw_target: Option<Vec<u8>> = None;
    let mut tags: Vec<(String, Vec<String>)> = Vec::new();

    while let Some((tag, value)) = read_tlv(bytes, &mut pos)? {
        match tag {
            0x01 => {
                if kind.is_some() || value.len() != 1 {
                    return Err("Invalid NUT-26 transport kind".into());
                }
                kind = Some(value[0]);
            }
            0x02 => {
                if raw_target.is_some() {
                    return Err("Duplicate NUT-26 transport target".into());
                }
                raw_target = Some(value);
            }
            0x03 => tags.push(decode_tag_tuple(&value)?),
            _ => {}
        }
    }

    let transport_type = match kind.ok_or("Missing NUT-26 transport kind")? {
        0x00 => CashuTransportType::Nostr,
        0x01 => CashuTransportType::HttpPost,
        _ => return Err("Unknown NUT-26 transport kind".into()),
    };

    match transport_type {
        CashuTransportType::Nostr => {
            let pk_bytes = raw_target.ok_or("Missing NUT-26 nostr pubkey")?;
            if pk_bytes.len() != 32 {
                return Err("Invalid NUT-26 nostr pubkey length".into());
            }
            let pk = NostrPublicKey::from_slice(&pk_bytes)
                .map_err(|e| format!("Invalid nostr pubkey: {e}"))?;
            let relays: Vec<RelayUrl> = tags
                .iter()
                .filter(|(k, _)| k == "r")
                .flat_map(|(_, vals)| vals.iter())
                .filter_map(|r| RelayUrl::parse(r).ok())
                .collect();
            let target = if relays.is_empty() {
                pk.to_bech32()
                    .map_err(|e| format!("Failed to encode npub: {e}"))?
            } else {
                Nip19Profile::new(pk, relays)
                    .to_bech32()
                    .map_err(|e| format!("Failed to encode nprofile: {e}"))?
            };
            let out_tags: Vec<Vec<String>> = tags
                .into_iter()
                .map(|(k, mut vals)| {
                    let mut row = Vec::with_capacity(1 + vals.len());
                    row.push(k);
                    row.append(&mut vals);
                    row
                })
                .collect();
            Ok(CashuTransport {
                _type: CashuTransportType::Nostr,
                target,
                tags: out_tags,
            })
        }
        CashuTransportType::HttpPost => {
            let target_bytes = raw_target.ok_or("Missing NUT-26 http target")?;
            let target =
                String::from_utf8(target_bytes).map_err(|_| "Invalid UTF-8 in http target")?;
            let out_tags = tags
                .into_iter()
                .map(|(k, mut vals)| {
                    let mut row = Vec::with_capacity(1 + vals.len());
                    row.push(k);
                    row.append(&mut vals);
                    row
                })
                .collect();
            Ok(CashuTransport {
                _type: CashuTransportType::HttpPost,
                target,
                tags: out_tags,
            })
        }
    }
}

fn encode_nut26_transport(t: &CashuTransport) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    match t._type {
        CashuTransportType::Nostr => {
            write_tlv(&mut out, 0x01, &[0x00])?;
            let raw_target = t.target.trim();
            let stripped = raw_target
                .get(..6)
                .filter(|p| p.eq_ignore_ascii_case("nostr:"))
                .map(|_| &raw_target[6..])
                .unwrap_or(raw_target);
            let (public_key, raw_profile_relays) = if let Ok(profile) =
                Nip19Profile::from_bech32(stripped)
            {
                (
                    profile.public_key,
                    profile
                        .relays
                        .into_iter()
                        .map(|r| r.to_string())
                        .collect::<Vec<_>>(),
                )
            } else if let Ok(pk) = NostrPublicKey::from_bech32(stripped) {
                (pk, Vec::new())
            } else if let Ok(pk) = NostrPublicKey::from_hex(stripped) {
                (pk, Vec::new())
            } else if let Ok(pk) = NostrPublicKey::parse(stripped) {
                (pk, Vec::new())
            } else {
                return Err(format!(
                    "Invalid Nostr transport target (expected nprofile1, npub1, or hex pubkey): {}",
                    t.target
                ));
            };
            let mut all_relays: Vec<String> = Vec::new();
            for relay in raw_profile_relays {
                if !all_relays.contains(&relay) {
                    all_relays.push(relay);
                }
            }
            write_tlv(&mut out, 0x02, public_key.as_bytes())?;
            for tag in &t.tags {
                if tag.is_empty() {
                    continue;
                }
                if (tag[0] == "relay" || tag[0] == "r") && tag.len() >= 2 {
                    for relay in &tag[1..] {
                        if !all_relays.contains(relay) {
                            all_relays.push(relay.clone());
                        }
                    }
                } else {
                    write_tlv(&mut out, 0x03, &encode_tag_tuple(tag)?)?;
                }
            }
            for relay in all_relays {
                write_tlv(&mut out, 0x03, &encode_tag_tuple(&["r".into(), relay])?)?;
            }
        }
        CashuTransportType::HttpPost => {
            write_tlv(&mut out, 0x01, &[0x01])?;
            write_tlv(&mut out, 0x02, t.target.as_bytes())?;
            for tag in &t.tags {
                if !tag.is_empty() {
                    write_tlv(&mut out, 0x03, &encode_tag_tuple(tag)?)?;
                }
            }
        }
    }
    Ok(out)
}

fn decode_nut26_supported_method(bytes: &[u8]) -> Result<CashuSupportedMethod, String> {
    let mut pos = 0usize;
    let mut method: Option<String> = None;
    let mut fee: Option<u64> = None;
    while let Some((tag, value)) = read_tlv(bytes, &mut pos)? {
        match tag {
            0x01 => {
                if method.is_some() {
                    return Err("Duplicate supported_method name".into());
                }
                method = Some(String::from_utf8(value).map_err(|_| "Invalid UTF-8")?);
            }
            0x02 => {
                if fee.is_some() || value.len() != 8 {
                    return Err("Invalid supported_method fee".into());
                }
                fee = Some(u64::from_be_bytes(
                    value.try_into().map_err(|_| "Invalid fee bytes")?,
                ));
            }
            _ => {}
        }
    }
    Ok(CashuSupportedMethod {
        method: method.ok_or("Missing supported_method name")?,
        fee,
    })
}

fn decode_nut26_nut10(bytes: &[u8]) -> Result<CashuNut10SecretRequest, String> {
    let mut pos = 0usize;
    let mut kind: Option<u8> = None;
    let mut data: Option<Vec<u8>> = None;
    let mut tags: Vec<(String, Vec<String>)> = Vec::new();
    while let Some((tag, value)) = read_tlv(bytes, &mut pos)? {
        match tag {
            0x01 => {
                if kind.is_some() || value.len() != 1 {
                    return Err("Invalid NUT-26 nut10 kind".into());
                }
                kind = Some(value[0]);
            }
            0x02 => {
                if data.is_some() {
                    return Err("Duplicate NUT-26 nut10 data".into());
                }
                data = Some(value);
            }
            0x03 => tags.push(decode_tag_tuple(&value)?),
            _ => {}
        }
    }
    let kind_str = match kind.ok_or("Missing NUT-26 nut10 kind")? {
        0 => "P2PK".to_string(),
        1 => "HTLC".to_string(),
        other => return Err(format!("Unknown NUT-10 kind {other}")),
    };
    let data_str =
        String::from_utf8(data.unwrap_or_default()).map_err(|_| "Invalid UTF-8 in nut10 data")?;
    let tags_opt = if tags.is_empty() {
        None
    } else {
        Some(
            tags.into_iter()
                .map(|(k, mut vals)| {
                    let mut row = Vec::with_capacity(1 + vals.len());
                    row.push(k);
                    row.append(&mut vals);
                    row
                })
                .collect(),
        )
    };
    Ok(CashuNut10SecretRequest {
        kind: kind_str,
        data: data_str,
        tags: tags_opt,
    })
}

fn encode_nut26_nut10(nut10: &CashuNut10SecretRequest) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let kind_val = match nut10.kind.as_str() {
        "P2PK" | "p2pk" => 0u8,
        "HTLC" | "htlc" => 1u8,
        other => return Err(format!("Unknown NUT-10 kind {other}")),
    };
    write_tlv(&mut out, 0x01, &[kind_val])?;
    write_tlv(&mut out, 0x02, nut10.data.as_bytes())?;
    if let Some(ref tags) = nut10.tags {
        for tag in tags {
            write_tlv(&mut out, 0x03, &encode_tag_tuple(tag)?)?;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_nut18_creqa_official_example() {
        let req_str = "creqApWF0gaNhdGVub3N0cmFheKlucHJvZmlsZTFxeTI4d3VtbjhnaGo3dW45ZDNzaGp0bnl2OWtoMnVld2Q5aHN6OW1od2RlbjV0ZTB3ZmprY2N0ZTljdXJ4dmVuOWVlaHFjdHJ2NWhzenJ0aHdkZW41dGUwZGVoaHh0bnZkYWtxcWd5ZGFxeTdjdXJrNDM5eWtwdGt5c3Y3dWRoZGh1NjhzdWNtMjk1YWtxZWZkZWhrZjBkNDk1Y3d1bmw1YWeBgmFuYjE3YWloYjdhOTAxNzZhYQphdWNzYXRhbYF4Imh0dHBzOi8vbm9mZWVzLnRlc3RudXQuY2FzaHUuc3BhY2U=";
        let parsed = CashuPaymentRequest::from_str(req_str).expect("parse creqA");
        assert_eq!(parsed.amount, Some(10));
        assert_eq!(parsed.unit.as_deref(), Some("sat"));
        assert_eq!(parsed.mints, vec!["https://nofees.testnut.cashu.space"]);
        assert_eq!(parsed.transports.len(), 1);
        assert_eq!(parsed.transports[0]._type, CashuTransportType::Nostr);
        assert_eq!(parsed.payment_id.as_deref(), Some("b7a90176"));

        // Roundtrip through our encoder
        let reencoded = parsed.to_creqa_string();
        let reparsed = CashuPaymentRequest::from_str(&reencoded).expect("reparse creqA");
        assert_eq!(parsed, reparsed);
    }

    #[test]
    fn decodes_nut26_creqb_official_example() {
        let req_str = "CREQB1QYQQWER9D4HNZV3NQGQQSQQQQQQQQQQRAQPSQQGQQSQQZQG9QQVXSAR5WPEN5TE0D45KUAPWV4UXZMTSD3JJUCM0D5RQQRJRDANXVET9YPCXZ7TDV4H8GXHR3TQ";
        let parsed = CashuPaymentRequest::from_str(req_str).expect("parse creqB");
        assert_eq!(parsed.amount, Some(1000));
        assert_eq!(parsed.unit.as_deref(), Some("sat"));
        assert_eq!(parsed.mints, vec!["https://mint.example.com"]);

        // Roundtrip through our bech32m encoder
        let reencoded = parsed.to_creqb_string().expect("encode creqB");
        let reparsed = CashuPaymentRequest::from_str(&reencoded).expect("reparse creqB");
        assert_eq!(parsed, reparsed);
    }

    #[test]
    fn cbor_and_tlv_reject_length_overflow_duplicates_and_trailing_bytes() {
        // Major type 2 (bytes), ai=27 (8-byte len = u64::MAX) -> must return Err, never panic.
        let mut bad_bytes = vec![(2 << 5) | 27];
        bad_bytes.extend_from_slice(&u64::MAX.to_be_bytes());
        assert!(cbor_decode(&bad_bytes).is_err());

        // Major type 3 (text), ai=27 (8-byte len = u64::MAX) -> must return Err, never panic.
        let mut bad_text = vec![(3 << 5) | 27];
        bad_text.extend_from_slice(&u64::MAX.to_be_bytes());
        assert!(cbor_decode(&bad_text).is_err());

        // Duplicate CBOR map keys must be rejected.
        // Map(2): "a" => 1, "a" => 2
        let dup_map = vec![0xa2, 0x61, b'a', 0x01, 0x61, b'a', 0x02];
        assert!(cbor_decode(&dup_map).is_err());

        // Trailing 1-2 byte truncated TLV header must error instead of silently returning None.
        let mut pos = 0usize;
        assert!(read_tlv(&[0x01, 0x00], &mut pos).is_err());

        // Malformed single_use (0x04) with non-0/1 byte or wrong length must be rejected.
        let bad_single_use = [0x04, 0x00, 0x01, 0x02];
        let hrp = bech32::Hrp::parse(CREQ_B_HRP).unwrap();
        let encoded = bech32::encode::<bech32::Bech32m>(hrp, &bad_single_use).unwrap();
        assert!(CashuPaymentRequest::from_str(&encoded).is_err());
    }

    #[test]
    fn nut26_encodes_npub_nostr_transport_with_relay_tags() {
        let keys = nostr::key::Keys::generate();
        let npub = keys.public_key().to_bech32().expect("npub");
        let req = CashuPaymentRequest {
            payment_id: Some("req-npub".into()),
            amount: Some(42),
            unit: Some("sat".into()),
            single_use: Some(true),
            mints: vec!["https://mint.example.com".into()],
            mint_preferred: Some(true),
            supported_methods: vec![CashuSupportedMethod {
                method: "bolt11".into(),
                fee: Some(5),
            }],
            description: Some("npub target".into()),
            transports: vec![CashuTransport {
                _type: CashuTransportType::Nostr,
                target: npub,
                tags: vec![
                    vec!["n".into(), "17".into()],
                    vec!["r".into(), "wss://relay.example.com".into()],
                ],
            }],
            nut10: None,
        };
        let creqb = req.to_creqb_string().expect("encode creqb with npub");
        let decoded = CashuPaymentRequest::from_str(&creqb).expect("decode creqb");
        assert_eq!(decoded.mint_preferred, Some(true));
        assert_eq!(decoded.supported_methods, req.supported_methods);
        assert_eq!(decoded.transports.len(), 1);
        let profile = Nip19Profile::from_bech32(&decoded.transports[0].target)
            .expect("decoded nprofile");
        assert_eq!(profile.public_key, keys.public_key());
        assert_eq!(profile.relays.len(), 1);

        // Uppercase NPUB1... and nostr:npub1... targets must also encode cleanly
        let mut upper_req = req.clone();
        upper_req.transports[0].target = keys.public_key().to_bech32().unwrap().to_ascii_uppercase();
        let creqb_upper = upper_req.to_creqb_string().expect("encode uppercase NPUB");
        let decoded_upper = CashuPaymentRequest::from_str(&creqb_upper).expect("decode uppercase NPUB");
        let profile_upper = Nip19Profile::from_bech32(&decoded_upper.transports[0].target).unwrap();
        assert_eq!(profile_upper.public_key, keys.public_key());
    }

    #[test]
    fn nut26_supports_reordered_transport_subtlvs_rejects_duplicate_targets_and_plain_bech32() {
        let keys = nostr::key::Keys::generate();
        let pk_bytes = keys.public_key().to_bytes();

        // 1. Reordered Nostr transport sub-TLVs: 0x03 (tag), then 0x02 (target), then 0x01 (kind)
        let mut nostr_t = Vec::new();
        write_tlv(
            &mut nostr_t,
            0x03,
            &encode_tag_tuple(&["r".into(), "wss://relay.example.com".into()]).unwrap(),
        )
        .unwrap();
        write_tlv(&mut nostr_t, 0x02, &pk_bytes).unwrap();
        write_tlv(&mut nostr_t, 0x01, &[0x00]).unwrap();
        let decoded_nostr = decode_nut26_transport(&nostr_t).expect("reordered nostr sub-TLVs");
        assert_eq!(decoded_nostr._type, CashuTransportType::Nostr);
        let profile = Nip19Profile::from_bech32(&decoded_nostr.target).unwrap();
        assert_eq!(profile.public_key, keys.public_key());
        assert_eq!(profile.relays.len(), 1);

        // 2. Reordered HTTP POST transport sub-TLVs: 0x02 (target) before 0x01 (kind)
        let mut http_t = Vec::new();
        write_tlv(&mut http_t, 0x02, b"https://pay.example.com/cb").unwrap();
        write_tlv(&mut http_t, 0x01, &[0x01]).unwrap();
        let decoded_http = decode_nut26_transport(&http_t).expect("reordered http sub-TLVs");
        assert_eq!(decoded_http._type, CashuTransportType::HttpPost);
        assert_eq!(decoded_http.target, "https://pay.example.com/cb");

        // 3. Duplicate 0x02 target sub-TLVs must be rejected
        let mut dup_t = Vec::new();
        write_tlv(&mut dup_t, 0x01, &[0x00]).unwrap();
        write_tlv(&mut dup_t, 0x02, &pk_bytes).unwrap();
        write_tlv(&mut dup_t, 0x02, &pk_bytes).unwrap();
        let dup_err = decode_nut26_transport(&dup_t).unwrap_err();
        assert!(
            dup_err.contains("Duplicate"),
            "expected duplicate target error, got: {dup_err}"
        );

        // 4. Plain Bech32 checksum (non-Bech32m) on creqb1 MUST be rejected
        let mut payload = Vec::new();
        write_tlv(&mut payload, 0x02, &1000u64.to_be_bytes()).unwrap();
        let hrp = bech32::Hrp::parse(CREQ_B_HRP).unwrap();
        let plain_bech32 = bech32::encode::<bech32::Bech32>(hrp, &payload).unwrap();
        let bech32m_valid = bech32::encode::<bech32::Bech32m>(hrp, &payload).unwrap();
        assert!(
            CashuPaymentRequest::from_str(&plain_bech32).is_err(),
            "creqb1 with plain Bech32 checksum must be rejected"
        );
        assert_eq!(
            CashuPaymentRequest::from_str(&bech32m_valid).unwrap().amount,
            Some(1000)
        );
    }

    #[test]
    fn cbor_decode_rejects_trailing_bytes_and_creqa_rejects_wrong_field_types() {
        // 1. Trailing garbage bytes after a valid CBOR map must fail.
        let mut valid_cbor = Vec::new();
        cbor_encode(
            &CborValue::Map(vec![(CborValue::Text("a".into()), CborValue::Unsigned(10))]),
            &mut valid_cbor,
        );
        assert!(cbor_decode(&valid_cbor).is_ok());
        valid_cbor.push(0x00);
        assert!(cbor_decode(&valid_cbor).is_err());

        // 2. creqA with wrong-typed fields (e.g. string "a", integer "u", string "m", etc.) must fail.
        let bad_cases = vec![
            CborValue::Map(vec![(
                CborValue::Text("a".into()),
                CborValue::Text("not-a-number".into()),
            )]),
            CborValue::Map(vec![(
                CborValue::Text("i".into()),
                CborValue::Unsigned(42),
            )]),
            CborValue::Map(vec![(
                CborValue::Text("u".into()),
                CborValue::Unsigned(1),
            )]),
            CborValue::Map(vec![(
                CborValue::Text("s".into()),
                CborValue::Text("true".into()),
            )]),
            CborValue::Map(vec![(
                CborValue::Text("m".into()),
                CborValue::Text("https://mint.example".into()),
            )]),
            CborValue::Map(vec![(
                CborValue::Text("mp".into()),
                CborValue::Unsigned(1),
            )]),
            CborValue::Map(vec![(
                CborValue::Text("d".into()),
                CborValue::Bool(true),
            )]),
            CborValue::Map(vec![(
                CborValue::Text("sm".into()),
                CborValue::Array(vec![CborValue::Map(vec![
                    (CborValue::Text("mn".into()), CborValue::Text("bolt11".into())),
                    (CborValue::Text("mf".into()), CborValue::Text("5".into())),
                ])]),
            )]),
            CborValue::Map(vec![(
                CborValue::Text("t".into()),
                CborValue::Text("nostr".into()),
            )]),
            CborValue::Map(vec![(
                CborValue::Text("nut10".into()),
                CborValue::Text("P2PK".into()),
            )]),
        ];
        for bad in bad_cases {
            let mut raw = Vec::new();
            cbor_encode(&bad, &mut raw);
            let creqa = format!("{CREQ_A_PREFIX}{}", URL_SAFE.encode(raw));
            assert!(
                CashuPaymentRequest::from_str(&creqa).is_err(),
                "wrong-typed creqA must be rejected: {bad:?}"
            );
        }

        // 3. Explicit CBOR Null for optional fields remains accepted.
        let null_map = CborValue::Map(vec![
            (CborValue::Text("i".into()), CborValue::Null),
            (CborValue::Text("a".into()), CborValue::Unsigned(5)),
            (CborValue::Text("d".into()), CborValue::Null),
        ]);
        let mut raw = Vec::new();
        cbor_encode(&null_map, &mut raw);
        let creqa = format!("{CREQ_A_PREFIX}{}", URL_SAFE.encode(raw));
        let parsed = CashuPaymentRequest::from_str(&creqa).expect("null optional fields accepted");
        assert_eq!(parsed.amount, Some(5));
        assert_eq!(parsed.payment_id, None);
        assert_eq!(parsed.description, None);
    }

    #[test]
    fn nut26_nostr_transport_uses_npub_without_relays_preserves_r_tags_and_deduplicates_multi_value_relays()
    {
        let keys = nostr::key::Keys::generate();
        let npub = keys.public_key().to_bech32().expect("npub");

        // 1. Relay-less Nostr transport decodes as npub1... (not nprofile1...).
        let req_no_relays = CashuPaymentRequest {
            amount: Some(10),
            transports: vec![CashuTransport {
                _type: CashuTransportType::Nostr,
                target: npub.clone(),
                tags: vec![vec!["n".into(), "17".into()]],
            }],
            ..Default::default()
        };
        let encoded_no_relays = req_no_relays.to_creqb_string().expect("encode relay-less");
        let decoded_no_relays =
            CashuPaymentRequest::from_str(&encoded_no_relays).expect("decode relay-less");
        assert_eq!(decoded_no_relays.transports.len(), 1);
        assert!(
            decoded_no_relays.transports[0].target.starts_with("npub1"),
            "relay-less Nostr transport must decode to npub, got {}",
            decoded_no_relays.transports[0].target
        );
        assert_eq!(decoded_no_relays.transports[0].target, npub);
        assert_eq!(
            decoded_no_relays.transports[0].tags,
            vec![vec!["n".to_string(), "17".to_string()]]
        );

        // 2. Multi-value ["r", r1, r2] + duplicate relays in nprofile/tags:
        //    - reads ALL values from ["r", r1, r2]
        //    - deduplicates relays on encode
        //    - preserves "r" tags on decode
        //    - re-encodes identically (idempotent roundtrip)
        let nprofile_with_r1 = Nip19Profile::new(
            keys.public_key(),
            vec![RelayUrl::parse("wss://r1.example.com").unwrap()],
        )
        .to_bech32()
        .unwrap();
        let req_multi = CashuPaymentRequest {
            amount: Some(25),
            transports: vec![CashuTransport {
                _type: CashuTransportType::Nostr,
                target: nprofile_with_r1,
                tags: vec![
                    vec!["n".into(), "17".into()],
                    vec![
                        "r".into(),
                        "wss://r1.example.com".into(),
                        "wss://r2.example.com".into(),
                    ],
                    vec!["relay".into(), "wss://r2.example.com".into(), "wss://r3.example.com".into()],
                ],
            }],
            ..Default::default()
        };
        let creqb_1 = req_multi.to_creqb_string().expect("encode multi-relay");
        let decoded_1 = CashuPaymentRequest::from_str(&creqb_1).expect("decode multi-relay");
        let profile = Nip19Profile::from_bech32(&decoded_1.transports[0].target).unwrap();
        assert_eq!(profile.public_key, keys.public_key());
        let decoded_relays: Vec<String> = profile.relays.iter().map(ToString::to_string).collect();
        assert_eq!(
            decoded_relays,
            vec![
                "wss://r1.example.com",
                "wss://r2.example.com",
                "wss://r3.example.com",
            ]
        );
        // "r" tags must be preserved on decode
        let r_tag_vals: Vec<&str> = decoded_1.transports[0]
            .tags
            .iter()
            .filter(|t| t.first().map(String::as_str) == Some("r"))
            .flat_map(|t| t[1..].iter().map(String::as_str))
            .collect();
        assert_eq!(
            r_tag_vals,
            vec![
                "wss://r1.example.com",
                "wss://r2.example.com",
                "wss://r3.example.com",
            ]
        );
        // Re-encoding decoded_1 (which has BOTH nprofile relays AND preserved "r" tags)
        // must deduplicate and remain stable.
        let creqb_2 = decoded_1.to_creqb_string().expect("re-encode stable");
        assert_eq!(creqb_1, creqb_2);
    }

    #[test]
    fn cashu_payment_request_serde_omits_none_fields() {
        let json = serde_json::to_value(CashuPaymentRequest::default()).unwrap();
        assert_eq!(json, serde_json::json!({}));
    }

    #[test]
    fn creqa_and_creqb_fail_closed_on_unsupported_nutroot() {
        // creqA with non-null "nutroot" map must be rejected fail-closed.
        let mut cbor = Vec::new();
        cbor_encode(
            &CborValue::Map(vec![
                (CborValue::Text("a".into()), CborValue::Unsigned(100)),
                (CborValue::Text("u".into()), CborValue::Text("sat".into())),
                (
                    CborValue::Text("nutroot".into()),
                    CborValue::Map(vec![(
                        CborValue::Text("k".into()),
                        CborValue::Text(format!("02{}", "11".repeat(32))),
                    )]),
                ),
            ]),
            &mut cbor,
        );
        let creqa_nutroot = format!(
            "{CREQ_A_PREFIX}{}",
            GeneralPurpose::new(&alphabet::URL_SAFE, GeneralPurposeConfig::new()).encode(&cbor)
        );
        let err = CashuPaymentRequest::from_str(&creqa_nutroot).unwrap_err();
        assert!(err.contains("nutroot"), "unexpected creqA error: {err}");

        // Explicit CBOR null for "nutroot" is ignored as absent.
        let mut cbor_null = Vec::new();
        cbor_encode(
            &CborValue::Map(vec![
                (CborValue::Text("a".into()), CborValue::Unsigned(100)),
                (CborValue::Text("u".into()), CborValue::Text("sat".into())),
                (CborValue::Text("nutroot".into()), CborValue::Null),
            ]),
            &mut cbor_null,
        );
        let creqa_null = format!(
            "{CREQ_A_PREFIX}{}",
            GeneralPurpose::new(&alphabet::URL_SAFE, GeneralPurposeConfig::new())
                .encode(&cbor_null)
        );
        let ok_null = CashuPaymentRequest::from_str(&creqa_null).expect("null nutroot is absent");
        assert_eq!(ok_null.amount, Some(100));

        // creqb1 with NUT-26 TLV tag 0x0b (nutroot) must fail closed.
        let mut tlv = Vec::new();
        write_tlv(&mut tlv, 0x02, &100u64.to_be_bytes()).unwrap();
        write_tlv(&mut tlv, 0x03, &[0x00]).unwrap();
        // Minimal nutroot sub-TLV: sub-tag 0x01 + 33-byte receiver key.
        let mut sub = Vec::new();
        let mut key_bytes = vec![0x02];
        key_bytes.extend_from_slice(&[0x11; 32]);
        write_tlv(&mut sub, 0x01, &key_bytes).unwrap();
        write_tlv(&mut tlv, 0x0b, &sub).unwrap();
        let hrp = Hrp::parse_unchecked(CREQ_B_HRP);
        let creqb_nutroot = bech32::encode::<Bech32m>(hrp, &tlv).unwrap();
        let err_b = CashuPaymentRequest::from_str(&creqb_nutroot).unwrap_err();
        assert!(err_b.contains("nutroot"), "unexpected creqb error: {err_b}");
    }

    #[test]
    fn creqa_rejects_cbor_floats_and_non_null_simple_values_instead_of_stripping_fields() {
        // Verify CBOR float16/float32/float64 and 1-byte simple decoding produce distinct variants.
        let f16_1_5 = cbor_decode(&[0xf9, 0x3e, 0x00]).expect("float16 1.5");
        assert_eq!(f16_1_5.as_f64(), Some(1.5));
        let mut f32_bytes = vec![0xfa];
        f32_bytes.extend_from_slice(&100.5f32.to_be_bytes());
        assert_eq!(
            cbor_decode(&f32_bytes).expect("float32").as_f64(),
            Some(100.5)
        );
        let mut f64_bytes = vec![0xfb];
        f64_bytes.extend_from_slice(&100.5f64.to_be_bytes());
        assert_eq!(
            cbor_decode(&f64_bytes).expect("float64").as_f64(),
            Some(100.5)
        );
        assert_eq!(
            cbor_decode(&[0xf8, 0x20]).expect("simple(32)"),
            CborValue::Simple(32)
        );
        assert_eq!(
            cbor_decode(&[0xf7]).expect("undefined"),
            CborValue::Simple(23)
        );

        // Build raw CBOR maps with `{ <key>: <raw_major7_bytes> }` for float16, float32, float64,
        // 1-byte simple(32), and undefined(23) across `"a"` and `"nut10"`.
        let major7_values: Vec<Vec<u8>> = vec![
            vec![0xf9, 0x3e, 0x00],
            f32_bytes,
            f64_bytes,
            vec![0xf8, 0x20],
            vec![0xf7],
        ];
        for key in ["a", "nut10", "nutroot"] {
            for raw_val in &major7_values {
                let mut cbor = Vec::new();
                cbor_encode_head(&mut cbor, 5, 1); // 1-entry map
                cbor_encode(&CborValue::Text(key.into()), &mut cbor);
                cbor.extend_from_slice(raw_val);
                let creqa = format!("{CREQ_A_PREFIX}{}", URL_SAFE.encode(&cbor));
                assert!(
                    CashuPaymentRequest::from_str(&creqa).is_err(),
                    "creqA with key '{key}' and raw major-7 {raw_val:02x?} must be rejected"
                );
            }
        }

        // Explicit CBOR null (0xf6) for optional fields continues to succeed.
        let mut null_cbor = Vec::new();
        cbor_encode_head(&mut null_cbor, 5, 2);
        cbor_encode(&CborValue::Text("a".into()), &mut null_cbor);
        null_cbor.push(0xf6);
        cbor_encode(&CborValue::Text("nut10".into()), &mut null_cbor);
        null_cbor.push(0xf6);
        let creqa_null = format!("{CREQ_A_PREFIX}{}", URL_SAFE.encode(&null_cbor));
        let parsed = CashuPaymentRequest::from_str(&creqa_null).expect("explicit null accepted");
        assert_eq!(parsed.amount, None);
        assert_eq!(parsed.nut10, None);
    }

    #[test]
    fn w2_p1_23_cbor_budget_hashset_dedup_and_creqb_case_handling() {
        // 1. Global node budget caps large maps/arrays and semantic tag chains.
        let mut big_arr = Vec::new();
        cbor_encode_head(&mut big_arr, 4, (MAX_CBOR_NODES + 1) as u64);
        big_arr.extend(std::iter::repeat_n(0x00u8, MAX_CBOR_NODES + 1));
        assert!(cbor_decode(&big_arr).is_err());

        // Indefinite map exceeding MAX_CBOR_NODES fails promptly in O(N) via HashSet.
        let mut big_map = vec![0xbf]; // indefinite map
        for i in 0..(MAX_CBOR_NODES as u64) {
            cbor_encode_head(&mut big_map, 0, i);
            big_map.push(0x00);
        }
        big_map.push(0xff);
        assert!(cbor_decode(&big_map).is_err());

        // Duplicate map keys with different CBOR integer encodings (0x00 vs 0x18 0x00) still collide.
        let dup_non_canonical = vec![0xa2, 0x00, 0x01, 0x18, 0x00, 0x02];
        assert!(cbor_decode(&dup_non_canonical).is_err());

        // Major-type 6 semantic tags consume node budget & depth.
        let mut tag_chain = vec![0xc0; MAX_CBOR_DEPTH + 2];
        tag_chain.push(0x00);
        assert!(cbor_decode(&tag_chain).is_err());

        // Input exceeding MAX_CBOR_BYTES fails immediately.
        let huge = vec![0x00; MAX_CBOR_BYTES + 1];
        assert!(cbor_decode(&huge).is_err());

        // 2. NUT-26 creqb1 accepts all-uppercase AND all-lowercase, rejects mixed case.
        let upper = "CREQB1QYQQWER9D4HNZV3NQGQQSQQQQQQQQQQRAQPSQQGQQSQQZQG9QQVXSAR5WPEN5TE0D45KUAPWV4UXZMTSD3JJUCM0D5RQQRJRDANXVET9YPCXZ7TDV4H8GXHR3TQ";
        let lower = upper.to_ascii_lowercase();
        let mut mixed = lower.clone();
        mixed.replace_range(0..1, "C");
        assert_eq!(CashuPaymentRequest::from_str(upper).unwrap().amount, Some(1000));
        assert_eq!(CashuPaymentRequest::from_str(&lower).unwrap().amount, Some(1000));
        assert!(CashuPaymentRequest::from_str(&mixed).is_err());
    }

    #[test]
    fn p2_16_creqb_rejects_non_zero_and_excess_bech32m_padding() {
        use bech32::primitives::iter::{ByteIterExt, Fe32IterExt};
        use bech32::Fe32;

        // 11-byte TLV (tag 0x02 + 2-byte len + 8-byte amount = 11 bytes):
        // 11 * 8 = 88 bits -> 18 fe32s (90 bits, 2 padding bits).
        let mut tlv = Vec::new();
        write_tlv(&mut tlv, 0x02, &1000u64.to_be_bytes()).unwrap();
        assert_eq!(tlv.len(), 11);
        let hrp = Hrp::parse_unchecked(CREQ_B_HRP);

        // Baseline valid creqb1 decodes cleanly.
        let valid = bech32::encode::<Bech32m>(hrp, &tlv).unwrap();
        assert_eq!(CashuPaymentRequest::from_str(&valid).unwrap().amount, Some(1000));

        // Non-zero trailing padding bit (set low bit of 18th fe32) with valid Bech32m checksum -> rejected.
        let mut non_zero_fes: Vec<Fe32> = tlv.iter().copied().bytes_to_fes().collect();
        assert_eq!(non_zero_fes.len() * 5 % 8, 2);
        let last = non_zero_fes.pop().unwrap();
        non_zero_fes.push(Fe32::try_from(last.to_u8() | 0b0000_0001).unwrap());
        let bad_nonzero: String = non_zero_fes
            .iter()
            .copied()
            .with_checksum::<Bech32m>(&hrp)
            .chars()
            .collect();
        assert!(
            CashuPaymentRequest::from_str(&bad_nonzero).is_err(),
            "creqb with non-zero trailing padding bits must be rejected"
        );

        // Excess padding bits (>= 5): append one Fe32::Q -> 19 * 5 = 95 bits, 95 % 8 = 7 >= 5 -> rejected.
        let mut excess_fes: Vec<Fe32> = tlv.iter().copied().bytes_to_fes().collect();
        excess_fes.push(Fe32::Q);
        assert_eq!(excess_fes.len() * 5 % 8, 7);
        let bad_excess: String = excess_fes
            .iter()
            .copied()
            .with_checksum::<Bech32m>(&hrp)
            .chars()
            .collect();
        assert!(
            CashuPaymentRequest::from_str(&bad_excess).is_err(),
            "creqb with excess padding bits (>= 5) must be rejected"
        );
    }
}
