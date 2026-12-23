//! Pure-Rust NIP-03 OpenTimestamps (`kind 1040`) Binary Proof Parser & Verifier
//!
//! Zero external OTS crates: uses workspace `bitcoin_hashes` (SHA-256, RIPEMD-160, SHA-1)
//! and `base64` with strict recursion/op/length bounds to prevent malformed-proof DoS.
use base64::Engine;
use bitcoin_hashes::{ripemd160, sha1, sha256};
use nostr::event::Event;

/// NIP-03 OpenTimestamps attestation event kind.
pub const KIND_NIP03_OTS: u16 = 1040;

/// Canonical 31-byte OpenTimestamps binary file header magic.
pub const OTS_HEADER_MAGIC: &[u8; 31] = b"\x00OpenTimestamps\x00\x00Proof\x00\xbf\x89\xe2\xe8\x84\xe8\x92\x94";

/// Attestation tag: Bitcoin block header Merkle root commitment.
pub const ATTESTATION_BITCOIN_TAG: [u8; 8] = [0x05, 0x88, 0x96, 0x0d, 0x73, 0xd7, 0x19, 0x01];

/// Attestation tag: Pending calendar server commitment.
pub const ATTESTATION_PENDING_TAG: [u8; 8] = [0x83, 0xdf, 0xe3, 0x0d, 0x2e, 0xf9, 0x0c, 0x8e];

const MAX_OPS: usize = 256;
const MAX_MSG_LEN: usize = 4096;
const MAX_DEPTH: usize = 64;

/// Parsed NIP-03 (`kind 1040`) event record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Nip03OtsRecord {
    pub event_id: String,
    pub target_event_id: String,
    pub pubkey: String,
    pub created_at: u64,
    pub ots_bytes: Vec<u8>,
}

/// Result of walking a binary `.ots` proof tree starting from a target event's 32-byte digest.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct OtsProofEvaluation {
    /// Confirmed Bitcoin commitments as `(block_height, expected_merkle_root_le_bytes)`.
    pub bitcoin_commitments: Vec<(u64, [u8; 32])>,
    /// Calendar server URIs for pending (not yet upgraded) commitments.
    pub pending_calendars: Vec<String>,
}

/// Errors encountered while decoding or verifying an OpenTimestamps proof.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OtsError {
    InvalidMagic,
    UnsupportedVersion(u64),
    UnsupportedDigestOp(u8),
    DigestMismatch,
    UnexpectedEof,
    UnsupportedOpcode(u8),
    LimitExceeded(&'static str),
    InvalidHeaderHex,
    MerkleRootMismatch,
}

impl std::fmt::Display for OtsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidMagic => f.write_str("Invalid OpenTimestamps magic header"),
            Self::UnsupportedVersion(v) => write!(f, "Unsupported OTS version: {v}"),
            Self::UnsupportedDigestOp(op) => write!(f, "Unsupported OTS file hash op: 0x{op:02x}"),
            Self::DigestMismatch => f.write_str("OTS proof digest does not match target event ID"),
            Self::UnexpectedEof => f.write_str("Truncated OpenTimestamps binary proof"),
            Self::UnsupportedOpcode(op) => write!(f, "Unsupported OTS opcode: 0x{op:02x}"),
            Self::LimitExceeded(why) => write!(f, "OTS proof safety limit exceeded: {why}"),
            Self::InvalidHeaderHex => f.write_str("Invalid 80-byte Bitcoin block header hex"),
            Self::MerkleRootMismatch => f.write_str("Computed OTS root does not match Bitcoin block Merkle root"),
        }
    }
}

/// Parse a NIP-03 `kind 1040` event into a [`Nip03OtsRecord`].
pub fn parse_nip03_ots_event(event: &Event) -> Option<Nip03OtsRecord> {
    if event.kind.as_u16() != KIND_NIP03_OTS {
        return None;
    }
    let target_event_id = event
        .tags
        .iter()
        .find(|t| t.kind() == "e")
        .and_then(|t| t.content())
        .map(str::trim)
        .filter(|s| s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit()))?
        .to_ascii_lowercase();
    let ots_bytes = base64::engine::general_purpose::STANDARD
        .decode(event.content.trim())
        .ok()?;
    Some(Nip03OtsRecord {
        event_id: event.id.to_hex(),
        target_event_id,
        pubkey: event.pubkey.to_hex(),
        created_at: event.created_at.as_secs(),
        ots_bytes,
    })
}

/// Wrap raw pending calendar commitment operations returned by an OTS calendar `/digest` endpoint
/// into a complete binary `.ots` proof file ready to base64-encode into a `kind 1040` event.
pub fn wrap_calendar_response_as_ots(target_event_id: &[u8; 32], calendar_ops: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(OTS_HEADER_MAGIC.len() + 2 + 32 + calendar_ops.len());
    out.extend_from_slice(OTS_HEADER_MAGIC);
    out.push(0x01); // version 1
    out.push(0x08); // SHA-256 file hash op
    out.extend_from_slice(target_event_id);
    out.extend_from_slice(calendar_ops);
    out
}

/// Evaluate a binary `.ots` proof against an expected 32-byte Nostr `EventId` digest.
pub fn evaluate_ots_proof(
    ots_bytes: &[u8],
    expected_event_id: &[u8; 32],
) -> Result<OtsProofEvaluation, OtsError> {
    let mut reader = SliceReader::new(ots_bytes);
    let magic = reader.read_exact(OTS_HEADER_MAGIC.len())?;
    if magic != OTS_HEADER_MAGIC {
        return Err(OtsError::InvalidMagic);
    }
    let version = reader.read_varuint()?;
    if version != 1 {
        return Err(OtsError::UnsupportedVersion(version));
    }
    let hash_op = reader.read_u8()?;
    if hash_op != 0x08 {
        return Err(OtsError::UnsupportedDigestOp(hash_op));
    }
    let file_digest = reader.read_exact(32)?;
    if file_digest != expected_event_id {
        return Err(OtsError::DigestMismatch);
    }
    let mut eval = OtsProofEvaluation::default();
    let mut op_count = 0usize;
    walk_timestamp(
        &mut reader,
        expected_event_id.to_vec(),
        &mut eval,
        &mut op_count,
        0,
    )?;
    Ok(eval)
}

/// Verify an OTS Bitcoin commitment digest against a raw 80-byte Bitcoin block header hex string.
/// Returns the block's `nTime` Unix timestamp (`u64`) on exact Merkle root match.
///
/// Note: Bitcoin block header bytes `[36..68]` are the Merkle root in internal little-endian byte order,
/// which matches the byte order committed by OpenTimestamps Bitcoin block attestations.
pub fn verify_bitcoin_header_commitment(
    header_hex: &str,
    expected_merkle_root: &[u8; 32],
) -> Result<u64, OtsError> {
    let bytes = hex::decode(header_hex.trim()).map_err(|_| OtsError::InvalidHeaderHex)?;
    if bytes.len() != 80 {
        return Err(OtsError::InvalidHeaderHex);
    }
    let merkle_root = &bytes[36..68];
    if merkle_root != expected_merkle_root {
        return Err(OtsError::MerkleRootMismatch);
    }
    let time_bytes: [u8; 4] = bytes[68..72]
        .try_into()
        .map_err(|_| OtsError::InvalidHeaderHex)?;
    Ok(u32::from_le_bytes(time_bytes) as u64)
}

fn walk_timestamp(
    reader: &mut SliceReader<'_>,
    msg: Vec<u8>,
    eval: &mut OtsProofEvaluation,
    op_count: &mut usize,
    depth: usize,
) -> Result<(), OtsError> {
    if depth > MAX_DEPTH {
        return Err(OtsError::LimitExceeded("max fork depth"));
    }
    if msg.len() > MAX_MSG_LEN {
        return Err(OtsError::LimitExceeded("max message length"));
    }
    let mut tag = reader.read_u8()?;
    while tag == 0xff {
        // Fork: read one branch recursively, then loop for the next sibling branch.
        walk_timestamp(reader, msg.clone(), eval, op_count, depth + 1)?;
        tag = reader.read_u8()?;
    }

    if tag == 0x00 {
        // Attestation leaf
        let att_tag = reader.read_exact(8)?;
        let payload_len = reader.read_varuint()? as usize;
        if payload_len > MAX_MSG_LEN {
            return Err(OtsError::LimitExceeded("attestation payload too large"));
        }
        let payload = reader.read_exact(payload_len)?;
        let mut att_reader = SliceReader::new(payload);
        if att_tag == ATTESTATION_BITCOIN_TAG {
            let block_height = att_reader.read_varuint()?;
            if msg.len() == 32 {
                let mut root = [0u8; 32];
                root.copy_from_slice(&msg);
                eval.bitcoin_commitments.push((block_height, root));
            }
        } else if att_tag == ATTESTATION_PENDING_TAG {
            let uri_len = att_reader.read_varuint()? as usize;
            if uri_len <= MAX_MSG_LEN
                && let Ok(uri_bytes) = att_reader.read_exact(uri_len)
                && let Ok(uri) = std::str::from_utf8(uri_bytes)
                && !eval.pending_calendars.iter().any(|u| u == uri)
            {
                eval.pending_calendars.push(uri.to_string());
            }
        }
        return Ok(());
    }

    *op_count += 1;
    if *op_count > MAX_OPS {
        return Err(OtsError::LimitExceeded("max operation count"));
    }

    let next_msg = match tag {
        // Append
        0xf0 => {
            let arg = reader.read_varbytes()?;
            if msg.len() + arg.len() > MAX_MSG_LEN {
                return Err(OtsError::LimitExceeded("append length"));
            }
            let mut out = msg;
            out.extend_from_slice(arg);
            out
        }
        // Prepend
        0xf1 => {
            let arg = reader.read_varbytes()?;
            if msg.len() + arg.len() > MAX_MSG_LEN {
                return Err(OtsError::LimitExceeded("prepend length"));
            }
            let mut out = Vec::with_capacity(arg.len() + msg.len());
            out.extend_from_slice(arg);
            out.extend_from_slice(&msg);
            out
        }
        // Reverse
        0xf2 => {
            let mut out = msg;
            out.reverse();
            out
        }
        // Hexlify
        0xf3 => {
            let encoded = hex::encode(&msg).into_bytes();
            if encoded.len() > MAX_MSG_LEN {
                return Err(OtsError::LimitExceeded("hexlify length"));
            }
            encoded
        }
        // SHA-1
        0x02 => sha1::Hash::hash(&msg).to_byte_array().to_vec(),
        // RIPEMD-160
        0x03 => ripemd160::Hash::hash(&msg).to_byte_array().to_vec(),
        // SHA-256
        0x08 => sha256::Hash::hash(&msg).to_byte_array().to_vec(),
        other => return Err(OtsError::UnsupportedOpcode(other)),
    };

    walk_timestamp(reader, next_msg, eval, op_count, depth + 1)
}

struct SliceReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> SliceReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn read_u8(&mut self) -> Result<u8, OtsError> {
        let b = *self.data.get(self.pos).ok_or(OtsError::UnexpectedEof)?;
        self.pos += 1;
        Ok(b)
    }

    fn read_exact(&mut self, len: usize) -> Result<&'a [u8], OtsError> {
        let end = self.pos.checked_add(len).ok_or(OtsError::UnexpectedEof)?;
        let slice = self
            .data
            .get(self.pos..end)
            .ok_or(OtsError::UnexpectedEof)?;
        self.pos = end;
        Ok(slice)
    }

    fn read_varuint(&mut self) -> Result<u64, OtsError> {
        let mut value: u64 = 0;
        let mut shift: u32 = 0;
        loop {
            let byte = self.read_u8()?;
            value |= ((byte & 0x7f) as u64)
                .checked_shl(shift)
                .ok_or(OtsError::LimitExceeded("varuint overflow"))?;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
            shift += 7;
            if shift >= 64 {
                return Err(OtsError::LimitExceeded("varuint shift overflow"));
            }
        }
    }

    fn read_varbytes(&mut self) -> Result<&'a [u8], OtsError> {
        let len = self.read_varuint()? as usize;
        if len > MAX_MSG_LEN {
            return Err(OtsError::LimitExceeded("varbytes length"));
        }
        self.read_exact(len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_varuint(buf: &mut Vec<u8>, mut v: u64) {
        loop {
            let mut byte = (v & 0x7f) as u8;
            v >>= 7;
            if v != 0 {
                byte |= 0x80;
            }
            buf.push(byte);
            if v == 0 {
                break;
            }
        }
    }

    #[test]
    fn verifies_synthetic_ots_proof_against_80_byte_bitcoin_header() {
        let event_id = [0x42u8; 32];
        let salt = b"nostr-ots-salt";

        // Compute expected Merkle root: SHA256(event_id || salt)
        let mut combined = event_id.to_vec();
        combined.extend_from_slice(salt);
        let expected_root: [u8; 32] = sha256::Hash::hash(&combined).to_byte_array();

        // Build binary .ots file with Fork -> Pending + BitcoinBlockHeaderAttestation(height=850000)
        let mut ops = Vec::new();
        ops.push(0xf0); // Append
        write_varuint(&mut ops, salt.len() as u64);
        ops.extend_from_slice(salt);
        ops.push(0x08); // SHA-256
        ops.push(0xff); // Fork
        // Branch 1: Pending calendar
        ops.push(0x00);
        ops.extend_from_slice(&ATTESTATION_PENDING_TAG);
        let uri = b"https://a.pool.opentimestamps.org";
        let mut pending_payload = Vec::new();
        write_varuint(&mut pending_payload, uri.len() as u64);
        pending_payload.extend_from_slice(uri);
        write_varuint(&mut ops, pending_payload.len() as u64);
        ops.extend_from_slice(&pending_payload);
        // Branch 2: Confirmed Bitcoin block 850_000
        ops.push(0x00);
        ops.extend_from_slice(&ATTESTATION_BITCOIN_TAG);
        let mut btc_payload = Vec::new();
        write_varuint(&mut btc_payload, 850_000);
        write_varuint(&mut ops, btc_payload.len() as u64);
        ops.extend_from_slice(&btc_payload);

        let ots_file = wrap_calendar_response_as_ots(&event_id, &ops);
        let eval = evaluate_ots_proof(&ots_file, &event_id).expect("valid ots proof");
        assert_eq!(
            eval.pending_calendars,
            vec!["https://a.pool.opentimestamps.org".to_string()]
        );
        assert_eq!(eval.bitcoin_commitments, vec![(850_000, expected_root)]);

        // Build 80-byte Bitcoin header embedding expected_root at [36..68] and timestamp at [68..72]
        let mut header = [0u8; 80];
        header[36..68].copy_from_slice(&expected_root);
        let block_time: u32 = 1_720_000_000;
        header[68..72].copy_from_slice(&block_time.to_le_bytes());
        let header_hex = hex::encode(header);

        let verified_time = verify_bitcoin_header_commitment(&header_hex, &expected_root)
            .expect("header matches commitment");
        assert_eq!(verified_time, block_time as u64);

        // Tampered digest fails cleanly
        let wrong_id = [0x99u8; 32];
        assert_eq!(
            evaluate_ots_proof(&ots_file, &wrong_id),
            Err(OtsError::DigestMismatch)
        );
    }
}
