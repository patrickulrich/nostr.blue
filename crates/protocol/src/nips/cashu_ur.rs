//! Pure-Rust Cashu NUT-16 Animated QR (`ur:bytes`) fountain encoder & decoder.
//!
//! Uses MIT-licensed `ur 0.5.2` + our minimal pure-Rust CBOR byte-string framing
//! so neither `cdk` nor `ciborium` is pulled into the main Web WASM binary.

#![cfg(feature = "cashu")]

use super::cashu_req::{cbor_decode, cbor_encode, CborValue};

/// Default maximum payload bytes per QR frame (per BC-UR `crypto-bytes` / Cashu NUT-16 animated QR standard).
pub const DEFAULT_MAX_FRAGMENT_LENGTH: usize = 100;
/// Expected UR type for NUT-16 animated Cashu tokens.
pub const TOKEN_UR_TYPE: &str = "bytes";
/// Expected UR type for BC-UR animated Bitcoin PSBTs (`ur:crypto-psbt/...`).
pub const PSBT_UR_TYPE: &str = "crypto-psbt";
/// Default maximum payload bytes per animated `ur:crypto-psbt` QR frame.
pub const DEFAULT_PSBT_MAX_FRAGMENT_LENGTH: usize = 120;
/// Maximum length of a single scanned UR string (aligned with CDK NUT-16).
pub const MAX_UR_PART_LENGTH: usize = 4_296;
/// Maximum number of source fragments accepted by the decoder.
pub const MAX_UR_FRAGMENT_COUNT: usize = 4 * 1024;
/// Maximum reconstructed message length (1 MiB).
pub const MAX_UR_MESSAGE_LENGTH: usize = 1024 * 1024;

/// Encode a Cashu token string (`cashuA…` / `cashuB…`) as a CBOR byte string
/// (matching the BC-UR `crypto-bytes` / Cashu NUT-16 animated QR wire encoding).
fn token_str_to_cbor(token_str: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(token_str.len() + 9);
    cbor_encode(&CborValue::Bytes(token_str.as_bytes().to_vec()), &mut out);
    out
}

/// Decode a CBOR byte string back to a UTF-8 Cashu token string.
fn cbor_to_token_str(cbor: &[u8]) -> Result<String, String> {
    match cbor_decode(cbor)? {
        CborValue::Bytes(bytes) => {
            String::from_utf8(bytes).map_err(|e| format!("UR payload is not valid UTF-8: {e}"))
        }
        _ => Err("UR payload is not a CBOR byte string".into()),
    }
}

fn parse_ur_type(part: &str) -> Result<&str, String> {
    let lower_prefix = part
        .get(..3)
        .ok_or_else(|| "UR string too short".to_string())?;
    if !lower_prefix.eq_ignore_ascii_case("ur:") {
        return Err("Missing 'ur:' scheme".into());
    }
    let rest = &part[3..];
    let slash = rest.find('/').ok_or_else(|| "Missing UR path separator".to_string())?;
    Ok(&rest[..slash])
}

/// Inspect the CBOR metadata header of a multi-part `ur:bytes` payload before
/// feeding it into `ur::Decoder` to enforce fragment/message size bounds.
fn validate_multi_part_metadata(payload: &[u8]) -> Result<(), String> {
    // UR multipart payload is a 5-element CBOR array: [seq_num, seq_len, msg_len, crc, data].
    let val = cbor_decode(payload)?;
    let arr = val
        .as_array()
        .ok_or_else(|| "Invalid multipart UR CBOR structure".to_string())?;
    if arr.len() < 3 {
        return Err("Multipart UR header missing fields".into());
    }
    let seq_len_u64 = arr[1]
        .as_u64()
        .ok_or_else(|| "Invalid multipart UR fragment count".to_string())?;
    let seq_len = u32::try_from(seq_len_u64)
        .ok()
        .and_then(|v| usize::try_from(v).ok())
        .filter(|&v| v > 0 && v <= MAX_UR_FRAGMENT_COUNT)
        .ok_or_else(|| {
            format!(
                "Invalid or excessive UR fragment count: {seq_len_u64} (max {MAX_UR_FRAGMENT_COUNT})"
            )
        })?;
    let _ = seq_len;
    let msg_len_u64 = arr[2]
        .as_u64()
        .ok_or_else(|| "Invalid multipart UR message length".to_string())?;
    let msg_len = u32::try_from(msg_len_u64)
        .ok()
        .and_then(|v| usize::try_from(v).ok())
        .filter(|&v| v <= MAX_UR_MESSAGE_LENGTH)
        .ok_or_else(|| {
            format!(
                "UR message too large: {msg_len_u64} bytes (max {MAX_UR_MESSAGE_LENGTH})"
            )
        })?;
    let _ = msg_len;
    Ok(())
}

/// Pure-Rust NUT-16 animated QR encoder for serialized Cashu token strings.
pub struct CashuTokenUrEncoder {
    encoder: ur::Encoder<'static>,
    cbor: Vec<u8>,
}

impl CashuTokenUrEncoder {
    /// Create a new encoder for a serialized Cashu token (`cashuA…` / `cashuB…`).
    pub fn new(token_str: &str, max_fragment_length: usize) -> Result<Self, String> {
        let trimmed = token_str.trim();
        if !trimmed.starts_with("cashuA") && !trimmed.starts_with("cashuB") {
            return Err("Invalid Cashu token prefix (expected cashuA or cashuB)".into());
        }
        let cbor = token_str_to_cbor(trimmed);
        let encoder = ur::Encoder::bytes(&cbor, max_fragment_length)
            .map_err(|e| format!("UR encoder init failed: {e}"))?;
        Ok(Self { encoder, cbor })
    }

    /// Return the next `ur:bytes/…` fragment to display as one QR frame.
    pub fn next_part(&mut self) -> Result<String, String> {
        if self.fragment_count() == 1 {
            let _ = self
                .encoder
                .next_part()
                .map_err(|e| format!("UR encode failed: {e}"))?;
            return Ok(ur::encode(&self.cbor, &ur::Type::Bytes));
        }
        self.encoder
            .next_part()
            .map_err(|e| format!("UR encode failed: {e}"))
    }

    pub fn current_index(&self) -> usize {
        self.encoder.current_index()
    }

    pub fn fragment_count(&self) -> usize {
        self.encoder.fragment_count()
    }

    pub fn is_single_fragment(&self) -> bool {
        self.fragment_count() == 1
    }
}

/// Pure-Rust NUT-16 animated QR fountain decoder.
#[derive(Default)]
pub struct CashuTokenUrDecoder {
    decoder: ur::Decoder,
    single_part: Option<Vec<u8>>,
}

impl CashuTokenUrDecoder {
    pub fn receive(&mut self, part: &str) -> Result<(), String> {
        let trimmed = part.trim();
        if trimmed.len() > MAX_UR_PART_LENGTH {
            return Err(format!(
                "UR part too large: {} bytes (max {MAX_UR_PART_LENGTH})",
                trimmed.len()
            ));
        }
        let ur_type = parse_ur_type(trimmed)?;
        if !ur_type.eq_ignore_ascii_case(TOKEN_UR_TYPE) {
            return Err(format!(
                "Unexpected UR type: expected '{TOKEN_UR_TYPE}', got '{ur_type}'"
            ));
        }
        let (kind, payload) =
            ur::decode(trimmed).map_err(|e| format!("Invalid UR fragment: {e}"))?;
        match kind {
            ur::ur::Kind::MultiPart => {
                validate_multi_part_metadata(&payload)?;
                self.decoder
                    .receive(trimmed)
                    .map_err(|e| format!("UR fountain decode error: {e}"))?;
            }
            ur::ur::Kind::SinglePart => {
                if payload.len() > MAX_UR_MESSAGE_LENGTH {
                    return Err(format!(
                        "UR message too large: {} bytes (max {MAX_UR_MESSAGE_LENGTH})",
                        payload.len()
                    ));
                }
                self.single_part = Some(payload);
            }
        }
        Ok(())
    }

    pub fn complete(&self) -> bool {
        self.single_part.is_some() || self.decoder.complete()
    }

    pub fn fragment_count(&self) -> usize {
        if self.single_part.is_some() {
            1
        } else {
            self.decoder.fragment_count()
        }
    }

    pub fn resolved_fragment_count(&self) -> Option<usize> {
        match &self.single_part {
            Some(_) => Some(1),
            None => self.decoder.resolved_fragment_count(),
        }
    }

    /// Return the reassembled Cashu token string once [`complete`](Self::complete) is true.
    pub fn token_string(&self) -> Result<Option<String>, String> {
        let payload = if let Some(ref single) = self.single_part {
            single.clone()
        } else if self.decoder.complete() {
            match self
                .decoder
                .message()
                .map_err(|e| format!("UR message extraction error: {e}"))?
            {
                Some(msg) => msg,
                None => return Ok(None),
            }
        } else {
            return Ok(None);
        };
        if payload.len() > MAX_UR_MESSAGE_LENGTH {
            return Err(format!(
                "Reassembled UR message too large: {} bytes (max {MAX_UR_MESSAGE_LENGTH})",
                payload.len()
            ));
        }
        let token = cbor_to_token_str(&payload)?;
        let trimmed = token.trim();
        if !trimmed.starts_with("cashuA") && !trimmed.starts_with("cashuB") {
            return Err("Reassembled UR payload is not a valid Cashu token".into());
        }
        Ok(Some(trimmed.to_string()))
    }
}

/// Encode raw BIP-174 PSBT bytes as a CBOR byte string (`major type 2`) per BC-UR `crypto-psbt`.
fn psbt_bytes_to_cbor(psbt_bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(psbt_bytes.len() + 9);
    cbor_encode(&CborValue::Bytes(psbt_bytes.to_vec()), &mut out);
    out
}

/// Decode a BC-UR `crypto-psbt` CBOR byte string back into raw PSBT bytes.
fn cbor_to_psbt_bytes(cbor: &[u8]) -> Result<Vec<u8>, String> {
    match cbor_decode(cbor)? {
        CborValue::Bytes(bytes) => {
            if bytes.is_empty() {
                return Err("UR crypto-psbt payload is empty".into());
            }
            Ok(bytes)
        }
        _ => Err("UR crypto-psbt payload is not a CBOR byte string".into()),
    }
}

/// Encode raw BIP-174 PSBT bytes into one or more BC-UR `ur:crypto-psbt/...` QR frames.
///
/// Wraps `psbt_bytes` in a CBOR byte string (`major type 2`) inside `UR("crypto-psbt", ...)`.
/// Single-fragment payloads return 1 static `ur:crypto-psbt/<payload>` frame; multi-fragment
/// payloads return `fragment_count` sequential parts plus fountain-code recovery frames so
/// looped animated QR playback recovers quickly even if camera frames are dropped.
pub fn encode_psbt_ur_frames(
    psbt_bytes: &[u8],
    max_fragment_len: usize,
) -> Result<Vec<String>, String> {
    if psbt_bytes.is_empty() {
        return Err("PSBT payload is empty".into());
    }
    if psbt_bytes.len() > MAX_UR_MESSAGE_LENGTH {
        return Err(format!(
            "PSBT payload too large: {} bytes (max {MAX_UR_MESSAGE_LENGTH})",
            psbt_bytes.len()
        ));
    }
    if max_fragment_len == 0 {
        return Err("max_fragment_len must be greater than zero".into());
    }
    let cbor = psbt_bytes_to_cbor(psbt_bytes);
    let mut encoder = ur::Encoder::new(&cbor, max_fragment_len, PSBT_UR_TYPE)
        .map_err(|e| format!("UR crypto-psbt encoder init failed: {e}"))?;
    let frag_count = encoder.fragment_count();
    if frag_count == 1 {
        return Ok(vec![ur::encode(&cbor, &ur::Type::Custom(PSBT_UR_TYPE))]);
    }
    let extra_fountain = (frag_count / 2).clamp(2, 16);
    let total_frames = frag_count.saturating_add(extra_fountain);
    let mut frames = Vec::with_capacity(total_frames);
    for _ in 0..total_frames {
        let part = encoder
            .next_part()
            .map_err(|e| format!("UR crypto-psbt encode failed: {e}"))?;
        frames.push(part);
    }
    Ok(frames)
}

/// Pure-Rust BC-UR `ur:crypto-psbt` fountain decoder for signed/unsigned BIP-174 PSBTs.
#[derive(Default)]
pub struct PsbtUrDecoder {
    decoder: ur::Decoder,
    single_part: Option<Vec<u8>>,
}

impl PsbtUrDecoder {
    /// Feed a single `ur:crypto-psbt/...` QR frame (case-insensitive) into the decoder.
    pub fn receive(&mut self, part: &str) -> Result<(), String> {
        let trimmed = part.trim();
        if trimmed.len() > MAX_UR_PART_LENGTH {
            return Err(format!(
                "UR part too large: {} bytes (max {MAX_UR_PART_LENGTH})",
                trimmed.len()
            ));
        }
        let ur_type = parse_ur_type(trimmed)?;
        if !ur_type.eq_ignore_ascii_case(PSBT_UR_TYPE) {
            return Err(format!(
                "Unexpected UR type: expected '{PSBT_UR_TYPE}', got '{ur_type}'"
            ));
        }
        let (kind, payload) =
            ur::decode(trimmed).map_err(|e| format!("Invalid UR crypto-psbt fragment: {e}"))?;
        match kind {
            ur::ur::Kind::MultiPart => {
                validate_multi_part_metadata(&payload)?;
                self.decoder
                    .receive(trimmed)
                    .map_err(|e| format!("UR crypto-psbt fountain decode error: {e}"))?;
            }
            ur::ur::Kind::SinglePart => {
                if payload.len() > MAX_UR_MESSAGE_LENGTH {
                    return Err(format!(
                        "UR crypto-psbt message too large: {} bytes (max {MAX_UR_MESSAGE_LENGTH})",
                        payload.len()
                    ));
                }
                self.single_part = Some(payload);
            }
        }
        Ok(())
    }

    pub fn complete(&self) -> bool {
        self.single_part.is_some() || self.decoder.complete()
    }

    pub fn fragment_count(&self) -> usize {
        if self.single_part.is_some() {
            1
        } else {
            self.decoder.fragment_count()
        }
    }

    pub fn resolved_fragment_count(&self) -> Option<usize> {
        match &self.single_part {
            Some(_) => Some(1),
            None => self.decoder.resolved_fragment_count(),
        }
    }

    /// Return the reassembled raw BIP-174 PSBT bytes once [`complete`](Self::complete) is true.
    pub fn psbt_bytes(&self) -> Result<Option<Vec<u8>>, String> {
        let payload = if let Some(ref single) = self.single_part {
            single.clone()
        } else if self.decoder.complete() {
            match self
                .decoder
                .message()
                .map_err(|e| format!("UR crypto-psbt message extraction error: {e}"))?
            {
                Some(msg) => msg,
                None => return Ok(None),
            }
        } else {
            return Ok(None);
        };
        if payload.len() > MAX_UR_MESSAGE_LENGTH {
            return Err(format!(
                "Reassembled UR crypto-psbt message too large: {} bytes (max {MAX_UR_MESSAGE_LENGTH})",
                payload.len()
            ));
        }
        let bytes = cbor_to_psbt_bytes(&payload)?;
        Ok(Some(bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_TOKEN: &str = "cashuBo2F0gaJhaUgArnK8b3V8bW9hcIGjYWFCAWFzWCRkZWFiYmVjYzAwMTExMTIyMjIzMzMzNDQ0NDU1NTU2NjY2NzhhY1ghAjAxMjM0NTY3ODlhYmNkZWYwMTIzNDU2Nzg5YWJjZGVmMDFhZGV0ZXN0YW14Gmh0dHBzOi8vbWludC5leGFtcGxlLmNvbWF1Y3NhdA==";

    #[test]
    fn single_and_multi_fragment_roundtrip_with_drops() {
        let mut enc = CashuTokenUrEncoder::new(SAMPLE_TOKEN, 24).expect("encoder");
        assert!(enc.fragment_count() > 1);
        let mut dec = CashuTokenUrDecoder::default();
        for _ in 0..200 {
            if dec.complete() {
                break;
            }
            let part = enc.next_part().expect("part");
            if enc.current_index().is_multiple_of(2) {
                dec.receive(&part).expect("receive");
            }
        }
        assert!(dec.complete());
        assert_eq!(dec.token_string().unwrap().as_deref(), Some(SAMPLE_TOKEN));
    }

    #[test]
    fn single_part_uppercase_and_wrong_type_rejection() {
        let mut enc = CashuTokenUrEncoder::new(SAMPLE_TOKEN, 1000).expect("encoder");
        assert!(enc.is_single_fragment());
        let part = enc.next_part().expect("part").to_ascii_uppercase();
        let mut dec = CashuTokenUrDecoder::default();
        dec.receive(&part).expect("uppercase receive");
        assert!(dec.complete());
        assert_eq!(dec.token_string().unwrap().as_deref(), Some(SAMPLE_TOKEN));

        let wrong = ur::encode(b"not-a-token", &ur::Type::Custom("crypto-psbt"));
        let mut dec2 = CashuTokenUrDecoder::default();
        assert!(dec2.receive(&wrong).is_err());
    }

    #[test]
    fn multipart_metadata_rejects_u64_truncation_attack() {
        // On 32-bit WASM, `(0x1_0000_0001u64 as usize)` would wrap to `1`.
        let mut payload = Vec::new();
        cbor_encode(
            &CborValue::Array(vec![
                CborValue::Unsigned(1),
                CborValue::Unsigned(0x1_0000_0001),
                CborValue::Unsigned(10),
                CborValue::Unsigned(0),
                CborValue::Bytes(vec![1, 2, 3]),
            ]),
            &mut payload,
        );
        assert!(validate_multi_part_metadata(&payload).is_err());

        let mut payload2 = Vec::new();
        cbor_encode(
            &CborValue::Array(vec![
                CborValue::Unsigned(1),
                CborValue::Unsigned(2),
                CborValue::Unsigned(0x1_0000_0001),
                CborValue::Unsigned(0),
                CborValue::Bytes(vec![1, 2, 3]),
            ]),
            &mut payload2,
        );
        assert!(validate_multi_part_metadata(&payload2).is_err());
    }

    #[test]
    fn psbt_ur_single_fragment_roundtrip_and_uppercase() {
        let mut psbt = vec![0x70, 0x73, 0x62, 0x74, 0xff]; // BIP-174 magic
        psbt.extend_from_slice(&[0x01, 0x00, 0x02, 0xaa, 0xbb, 0xcc, 0x00]);
        let frames = encode_psbt_ur_frames(&psbt, 200).expect("single-frame encode");
        assert_eq!(frames.len(), 1);
        assert!(frames[0].starts_with("ur:crypto-psbt/"));

        let mut dec = PsbtUrDecoder::default();
        dec.receive(&frames[0].to_ascii_uppercase())
            .expect("uppercase single-part receive");
        assert!(dec.complete());
        assert_eq!(dec.fragment_count(), 1);
        assert_eq!(dec.resolved_fragment_count(), Some(1));
        assert_eq!(dec.psbt_bytes().unwrap(), Some(psbt));
    }

    #[test]
    fn psbt_ur_multi_fragment_fountain_roundtrip_with_drops() {
        let mut psbt = vec![0x70, 0x73, 0x62, 0x74, 0xff];
        for i in 0u16..320 {
            psbt.push((i.wrapping_mul(37) & 0xff) as u8);
        }
        let frames = encode_psbt_ur_frames(&psbt, 40).expect("multi-frame encode");
        assert!(frames.len() > 8);
        assert!(frames.iter().all(|f| f.starts_with("ur:crypto-psbt/")));

        // Drop the first source fragment to exercise fountain-code recovery.
        let mut dec = PsbtUrDecoder::default();
        for (idx, frame) in frames.iter().enumerate() {
            if idx == 0 {
                continue;
            }
            dec.receive(frame).expect("multi-part receive");
            if dec.complete() {
                break;
            }
        }
        assert!(dec.complete(), "fountain recovery should complete despite dropped first frame");
        assert_eq!(dec.psbt_bytes().unwrap(), Some(psbt));
    }

    #[test]
    fn psbt_ur_rejects_wrong_type_and_non_bytes_cbor() {
        let wrong_type = ur::encode(b"hello", &ur::Type::Bytes);
        let mut dec = PsbtUrDecoder::default();
        assert!(dec.receive(&wrong_type).is_err());

        // Encode a CBOR integer (not a CBOR byte string) under ur:crypto-psbt.
        let mut non_bytes_cbor = Vec::new();
        cbor_encode(&CborValue::Unsigned(42), &mut non_bytes_cbor);
        let bad_ur = ur::encode(&non_bytes_cbor, &ur::Type::Custom(PSBT_UR_TYPE));
        let mut dec2 = PsbtUrDecoder::default();
        dec2.receive(&bad_ur).expect("transport valid");
        assert!(dec2.psbt_bytes().is_err());

        assert!(encode_psbt_ur_frames(&[], 100).is_err());
        assert!(encode_psbt_ur_frames(&[1, 2, 3], 0).is_err());
    }
}
