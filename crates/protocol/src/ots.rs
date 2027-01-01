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
const MAX_FORK_DEPTH: usize = 64;
const MAX_BITCOIN_COMMITMENTS: usize = 8;
const MAX_PENDING_CALENDARS: usize = 16;

/// Parsed NIP-03 (`kind 1040`) event record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Nip03OtsRecord {
    pub event_id: String,
    pub target_event_id: String,
    pub pubkey: String,
    pub created_at: u64,
    pub ots_bytes: Vec<u8>,
}

/// Pending OpenTimestamps calendar commitment ready for `/timestamp/<hex>` upgrade polling.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OtsPendingCommitment {
    pub calendar_url: String,
    pub commitment: Vec<u8>,
}

/// Result of walking a binary `.ots` proof tree starting from a target event's 32-byte digest.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct OtsProofEvaluation {
    /// Confirmed Bitcoin commitments as `(block_height, expected_merkle_root_le_bytes)`.
    pub bitcoin_commitments: Vec<(u64, [u8; 32])>,
    /// Calendar server URIs for pending (not yet upgraded) commitments.
    pub pending_calendars: Vec<String>,
    /// Pending calendar commitments `(calendar_url, commitment_digest_bytes)` for upgrade polling.
    pub pending_commitments: Vec<OtsPendingCommitment>,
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
    BlockHashMismatch,
    InvalidProofOfWork,
    NotYetConfirmed,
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
            Self::BlockHashMismatch => f.write_str("Bitcoin block header hash does not match expected block hash"),
            Self::InvalidProofOfWork => f.write_str("Bitcoin block header does not satisfy compact nBits PoW target"),
            Self::NotYetConfirmed => f.write_str("Calendar response does not yet contain a Bitcoin block attestation"),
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
    let mut path_ops = Vec::new();
    let mut paths = PathRecorder::default();
    walk_timestamp(
        &mut reader,
        expected_event_id.to_vec(),
        &mut eval,
        &mut op_count,
        0,
        &mut path_ops,
        &mut paths,
    )?;
    Ok(eval)
}

/// Upgrade a pending `.ots` proof using the raw timestamp operations returned by
/// `GET <calendar_url>/timestamp/<hex(commitment)>`, emitting a clean NIP-03
/// compliant binary `.ots` file containing **only** a single confirmed Bitcoin
/// block attestation and zero pending calendar references.
pub fn upgrade_ots_proof_with_calendar_response(
    pending_ots: &[u8],
    expected_event_id: &[u8; 32],
    calendar_url: &str,
    commitment: &[u8],
    upgraded_tail_ops: &[u8],
) -> Result<Vec<u8>, OtsError> {
    let mut reader = SliceReader::new(pending_ots);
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
    let mut pending_eval = OtsProofEvaluation::default();
    let mut op_count = 0usize;
    let mut prefix_buf = Vec::new();
    let mut pending_paths = PathRecorder::default();
    walk_timestamp(
        &mut reader,
        expected_event_id.to_vec(),
        &mut pending_eval,
        &mut op_count,
        0,
        &mut prefix_buf,
        &mut pending_paths,
    )?;

    let target_cal = calendar_url.trim().trim_end_matches('/');
    let prefix_ops = pending_paths
        .pending_paths
        .into_iter()
        .find(|(uri, commit, _)| {
            uri.trim().trim_end_matches('/').eq_ignore_ascii_case(target_cal)
                && commit.as_slice() == commitment
        })
        .map(|(_, _, ops)| ops)
        .ok_or(OtsError::DigestMismatch)?;

    let mut tail_reader = SliceReader::new(upgraded_tail_ops);
    let mut tail_eval = OtsProofEvaluation::default();
    let mut tail_ops_count = 0usize;
    let mut tail_buf = Vec::new();
    let mut tail_paths = PathRecorder::default();
    walk_timestamp(
        &mut tail_reader,
        commitment.to_vec(),
        &mut tail_eval,
        &mut tail_ops_count,
        0,
        &mut tail_buf,
        &mut tail_paths,
    )?;

    let (block_height, tail_ops) = tail_paths
        .bitcoin_paths
        .into_iter()
        .next()
        .ok_or(OtsError::NotYetConfirmed)?;

    let mut btc_payload = Vec::new();
    write_varuint(&mut btc_payload, block_height);

    let mut single_path_ops =
        Vec::with_capacity(prefix_ops.len() + tail_ops.len() + 16 + btc_payload.len());
    single_path_ops.extend_from_slice(&prefix_ops);
    single_path_ops.extend_from_slice(&tail_ops);
    single_path_ops.push(0x00);
    single_path_ops.extend_from_slice(&ATTESTATION_BITCOIN_TAG);
    write_varuint(&mut single_path_ops, btc_payload.len() as u64);
    single_path_ops.extend_from_slice(&btc_payload);

    let upgraded = wrap_calendar_response_as_ots(expected_event_id, &single_path_ops);
    let check = evaluate_ots_proof(&upgraded, expected_event_id)?;
    if check.bitcoin_commitments.is_empty() || !check.pending_calendars.is_empty() {
        return Err(OtsError::NotYetConfirmed);
    }
    Ok(upgraded)
}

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

#[derive(Default)]
struct PathRecorder {
    pending_paths: Vec<(String, Vec<u8>, Vec<u8>)>,
    bitcoin_paths: Vec<(u64, Vec<u8>)>,
}

/// Decode Bitcoin compact `nBits` into a 32-byte big-endian Proof-of-Work target.
fn decode_nbits_target_be(nbits: u32) -> Option<[u8; 32]> {
    let exponent = (nbits >> 24) as usize;
    let mantissa = nbits & 0x00ff_ffff;
    // Reject negative/zero targets and targets overflowing 256 bits.
    if mantissa == 0 || (mantissa & 0x0080_0000) != 0 || exponent > 32 {
        return None;
    }
    let mut target = [0u8; 32];
    if exponent == 0 {
        return None;
    }
    if exponent <= 3 {
        let shifted = mantissa >> (8 * (3 - exponent));
        if shifted == 0 {
            return None;
        }
        let bytes = shifted.to_be_bytes();
        target[29..32].copy_from_slice(&bytes[1..4]);
    } else {
        // Place the 3-byte mantissa at big-endian index `32 - exponent`.
        let start = 32 - exponent;
        if start + 3 > 32 {
            return None;
        }
        target[start] = ((mantissa >> 16) & 0xff) as u8;
        target[start + 1] = ((mantissa >> 8) & 0xff) as u8;
        target[start + 2] = (mantissa & 0xff) as u8;
    }
    Some(target)
}

/// Verify an OTS Bitcoin commitment digest against a raw 80-byte Bitcoin block header hex string
/// AND verify that `sha256d(header)` satisfies the header's compact `nBits` Proof-of-Work target
/// and (when provided) matches `expected_block_hash_hex` (big-endian display hex).
/// Returns the block's `nTime` Unix timestamp (`u64`) on exact verification.
///
/// Note: Bitcoin block header bytes `[36..68]` are the Merkle root in internal little-endian byte order,
/// which matches the byte order committed by OpenTimestamps Bitcoin block attestations.
pub fn verify_bitcoin_header_commitment_with_hash(
    header_hex: &str,
    expected_block_hash_hex: Option<&str>,
    expected_merkle_root: &[u8; 32],
) -> Result<u64, OtsError> {
    let bytes = hex::decode(header_hex.trim()).map_err(|_| OtsError::InvalidHeaderHex)?;
    if bytes.len() != 80 {
        return Err(OtsError::InvalidHeaderHex);
    }

    // Double SHA-256 block header hash (reversed to big-endian display order).
    let first = sha256::Hash::hash(&bytes);
    let mut hash_be = sha256::Hash::hash(&first.to_byte_array()).to_byte_array();
    hash_be.reverse();

    // Verify expected block hash if supplied by caller.
    if let Some(expected_hash) = expected_block_hash_hex {
        let trimmed = expected_hash.trim();
        if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(OtsError::BlockHashMismatch);
        }
        let expected_bytes = hex::decode(trimmed).map_err(|_| OtsError::BlockHashMismatch)?;
        if expected_bytes.as_slice() != hash_be.as_slice() {
            return Err(OtsError::BlockHashMismatch);
        }
    }

    // Verify compact `nBits` Proof-of-Work (`hash_be <= target_be`).
    let nbits_bytes: [u8; 4] = bytes[72..76]
        .try_into()
        .map_err(|_| OtsError::InvalidHeaderHex)?;
    let nbits = u32::from_le_bytes(nbits_bytes);
    let target_be = decode_nbits_target_be(nbits).ok_or(OtsError::InvalidProofOfWork)?;
    if hash_be > target_be {
        return Err(OtsError::InvalidProofOfWork);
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

/// Verify an OTS Bitcoin commitment digest against a raw 80-byte Bitcoin block header hex string
/// (checking `nBits` PoW and Merkle root match).
pub fn verify_bitcoin_header_commitment(
    header_hex: &str,
    expected_merkle_root: &[u8; 32],
) -> Result<u64, OtsError> {
    verify_bitcoin_header_commitment_with_hash(header_hex, None, expected_merkle_root)
}

fn walk_timestamp(
    reader: &mut SliceReader<'_>,
    mut msg: Vec<u8>,
    eval: &mut OtsProofEvaluation,
    op_count: &mut usize,
    fork_depth: usize,
    path_ops: &mut Vec<u8>,
    paths: &mut PathRecorder,
) -> Result<(), OtsError> {
    if fork_depth > MAX_FORK_DEPTH {
        return Err(OtsError::LimitExceeded("max fork depth"));
    }

    // Iterate linearly along chains of operations so legitimate deep Merkle proofs
    // (>64 sequential ops) are never falsely rejected by `MAX_FORK_DEPTH`, while every
    // fork, attestation leaf, and operation counts strictly against `MAX_OPS`.
    loop {
        if msg.len() > MAX_MSG_LEN {
            return Err(OtsError::LimitExceeded("max message length"));
        }
        let mut tag = reader.read_u8()?;
        while tag == 0xff {
            *op_count += 1;
            if *op_count > MAX_OPS {
                return Err(OtsError::LimitExceeded("max operation count"));
            }
            // Fork: read one branch recursively (incrementing fork depth), then loop for next sibling.
            let mut branch_ops = path_ops.clone();
            walk_timestamp(
                reader,
                msg.clone(),
                eval,
                op_count,
                fork_depth + 1,
                &mut branch_ops,
                paths,
            )?;
            tag = reader.read_u8()?;
        }

        if tag == 0x00 {
            *op_count += 1;
            if *op_count > MAX_OPS {
                return Err(OtsError::LimitExceeded("max operation count"));
            }
            // Attestation leaf
            let att_tag = reader.read_exact(8)?;
            let payload_len =
                reader.read_bounded_len(MAX_MSG_LEN, "attestation payload too large")?;
            let payload = reader.read_exact(payload_len)?;
            let mut att_reader = SliceReader::new(payload);
            if att_tag == ATTESTATION_BITCOIN_TAG {
                if eval.bitcoin_commitments.len() >= MAX_BITCOIN_COMMITMENTS {
                    return Err(OtsError::LimitExceeded("max bitcoin commitments"));
                }
                let block_height = att_reader.read_varuint()?;
                if msg.len() == 32 {
                    let mut root = [0u8; 32];
                    root.copy_from_slice(&msg);
                    if !eval
                        .bitcoin_commitments
                        .iter()
                        .any(|&(h, r)| h == block_height && r == root)
                    {
                        eval.bitcoin_commitments.push((block_height, root));
                        paths.bitcoin_paths.push((block_height, path_ops.clone()));
                    }
                }
            } else if att_tag == ATTESTATION_PENDING_TAG {
                let uri_len =
                    att_reader.read_bounded_len(MAX_MSG_LEN, "pending calendar uri too large")?;
                if let Ok(uri_bytes) = att_reader.read_exact(uri_len)
                    && let Ok(uri) = std::str::from_utf8(uri_bytes)
                    && crate::validation::is_valid_http_url(uri)
                {
                    if eval.pending_calendars.len() < MAX_PENDING_CALENDARS
                        && !eval.pending_calendars.iter().any(|u| u == uri)
                    {
                        eval.pending_calendars.push(uri.to_string());
                    }
                    if eval.pending_commitments.len() < MAX_PENDING_CALENDARS
                        && !eval
                            .pending_commitments
                            .iter()
                            .any(|c| c.calendar_url == uri && c.commitment == msg)
                    {
                        eval.pending_commitments.push(OtsPendingCommitment {
                            calendar_url: uri.to_string(),
                            commitment: msg.clone(),
                        });
                        paths
                            .pending_paths
                            .push((uri.to_string(), msg.clone(), path_ops.clone()));
                    }
                }
            }
            return Ok(());
        }

        *op_count += 1;
        if *op_count > MAX_OPS {
            return Err(OtsError::LimitExceeded("max operation count"));
        }

        let op_start = reader.pos - 1;
        msg = match tag {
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
        path_ops.extend_from_slice(&reader.data[op_start..reader.pos]);
    }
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
            // Reject non-canonical LEB128 with redundant trailing zero bytes (e.g. [0x80, 0x00]).
            if shift > 0 && byte == 0 {
                return Err(OtsError::LimitExceeded("non-canonical varuint"));
            }
            // On the 10th byte (shift == 63), only bit 0 fits in u64 (no continuation bit or bits 64..69).
            if shift == 63 && byte > 1 {
                return Err(OtsError::LimitExceeded("varuint overflow"));
            }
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

    fn read_bounded_len(&mut self, max: usize, label: &'static str) -> Result<usize, OtsError> {
        let raw = self.read_varuint()?;
        if raw > max as u64 {
            return Err(OtsError::LimitExceeded(label));
        }
        usize::try_from(raw).map_err(|_| OtsError::LimitExceeded(label))
    }

    fn read_varbytes(&mut self) -> Result<&'a [u8], OtsError> {
        let len = self.read_bounded_len(MAX_MSG_LEN, "varbytes length")?;
        self.read_exact(len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

        // Build 80-byte Bitcoin header embedding expected_root at [36..68], timestamp at [68..72],
        // and regtest-difficulty compact nBits (`0x207fffff`) mined to a valid nonce.
        let mut header = [0u8; 80];
        header[36..68].copy_from_slice(&expected_root);
        let block_time: u32 = 1_720_000_000;
        header[68..72].copy_from_slice(&block_time.to_le_bytes());
        let regtest_nbits: u32 = 0x207f_ffff;
        header[72..76].copy_from_slice(&regtest_nbits.to_le_bytes());
        let mut block_hash_hex = String::new();
        for nonce in 0u32..1000 {
            header[76..80].copy_from_slice(&nonce.to_le_bytes());
            let mut h = sha256::Hash::hash(&sha256::Hash::hash(&header).to_byte_array()).to_byte_array();
            h.reverse();
            if h[0] < 0x7f {
                block_hash_hex = hex::encode(h);
                break;
            }
        }
        let header_hex = hex::encode(header);

        let verified_time = verify_bitcoin_header_commitment_with_hash(
            &header_hex,
            Some(&block_hash_hex),
            &expected_root,
        )
        .expect("header matches commitment, hash, and PoW");
        assert_eq!(verified_time, block_time as u64);

        // Wrong expected block hash fails cleanly.
        assert_eq!(
            verify_bitcoin_header_commitment_with_hash(
                &header_hex,
                Some(&"0".repeat(64)),
                &expected_root,
            ),
            Err(OtsError::BlockHashMismatch)
        );

        // Zero/invalid nBits fails PoW check.
        let mut bad_pow = header;
        bad_pow[72..76].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(
            verify_bitcoin_header_commitment(&hex::encode(bad_pow), &expected_root),
            Err(OtsError::InvalidProofOfWork)
        );

        // Deep linear chain (> 64 ops) succeeds now that linear ops are separated from fork depth.
        let mut deep_ops = vec![0x08; 80]; // SHA-256
        deep_ops.push(0x00);
        deep_ops.extend_from_slice(&ATTESTATION_BITCOIN_TAG);
        let mut deep_payload = Vec::new();
        write_varuint(&mut deep_payload, 850_001);
        write_varuint(&mut deep_ops, deep_payload.len() as u64);
        deep_ops.extend_from_slice(&deep_payload);
        let deep_ots = wrap_calendar_response_as_ots(&event_id, &deep_ops);
        assert!(evaluate_ots_proof(&deep_ots, &event_id).is_ok());

        // Tampered digest fails cleanly
        let wrong_id = [0x99u8; 32];
        assert_eq!(
            evaluate_ots_proof(&ots_file, &wrong_id),
            Err(OtsError::DigestMismatch)
        );
    }

    #[test]
    fn rejects_64bit_varuint_lengths_exceeding_u32_max_without_truncation() {
        let event_id = [0x11u8; 32];
        // Value 0x1_0000_0010 would silently truncate to 16 on 32-bit wasm32 if cast via `as usize`.
        let huge_len: u64 = 0x1_0000_0010;

        // 1. Attestation payload length > MAX_MSG_LEN (and > u32::MAX)
        let mut att_ops = Vec::new();
        att_ops.push(0x00);
        att_ops.extend_from_slice(&ATTESTATION_BITCOIN_TAG);
        write_varuint(&mut att_ops, huge_len);
        att_ops.extend_from_slice(&[0u8; 16]);
        let att_ots = wrap_calendar_response_as_ots(&event_id, &att_ops);
        assert!(matches!(
            evaluate_ots_proof(&att_ots, &event_id),
            Err(OtsError::LimitExceeded(_))
        ));

        // 2. Pending calendar URI length > MAX_MSG_LEN (and > u32::MAX)
        let mut uri_payload = Vec::new();
        write_varuint(&mut uri_payload, huge_len);
        uri_payload.extend_from_slice(b"https://a.test!!");
        let mut uri_ops = Vec::new();
        uri_ops.push(0x00);
        uri_ops.extend_from_slice(&ATTESTATION_PENDING_TAG);
        write_varuint(&mut uri_ops, uri_payload.len() as u64);
        uri_ops.extend_from_slice(&uri_payload);
        let uri_ots = wrap_calendar_response_as_ots(&event_id, &uri_ops);
        assert!(matches!(
            evaluate_ots_proof(&uri_ots, &event_id),
            Err(OtsError::LimitExceeded(_))
        ));

        // 3. Append (0xf0) and Prepend (0xf1) varbytes length > MAX_MSG_LEN (and > u32::MAX)
        for op in [0xf0u8, 0xf1u8] {
            let mut vb_ops = Vec::new();
            vb_ops.push(op);
            write_varuint(&mut vb_ops, huge_len);
            vb_ops.extend_from_slice(&[0xaa; 16]);
            let vb_ots = wrap_calendar_response_as_ots(&event_id, &vb_ops);
            assert!(
                matches!(
                    evaluate_ots_proof(&vb_ots, &event_id),
                    Err(OtsError::LimitExceeded(_))
                ),
                "op 0x{op:02x} must reject 64-bit length overflow"
            );
        }
    }

    #[test]
    fn upgrades_pending_calendar_proof_into_single_confirmed_bitcoin_ots() {
        let event_id = [0x33u8; 32];
        let cal_url = "https://a.pool.opentimestamps.org";
        let salt1 = b"cal-nonce";
        let salt2 = b"btc-merkle-sibling";

        // Commitment = SHA256(event_id || salt1)
        let mut step1 = event_id.to_vec();
        step1.extend_from_slice(salt1);
        let commitment: [u8; 32] = sha256::Hash::hash(&step1).to_byte_array();

        // Final Merkle root = SHA256(salt2 || commitment)
        let mut step2 = salt2.to_vec();
        step2.extend_from_slice(&commitment);
        let expected_root: [u8; 32] = sha256::Hash::hash(&step2).to_byte_array();

        // Pending proof returned by POST /digest
        let mut pending_ops = Vec::new();
        pending_ops.push(0xf0); // Append salt1
        write_varuint(&mut pending_ops, salt1.len() as u64);
        pending_ops.extend_from_slice(salt1);
        pending_ops.push(0x08); // SHA-256
        pending_ops.push(0x00);
        pending_ops.extend_from_slice(&ATTESTATION_PENDING_TAG);
        let mut pending_payload = Vec::new();
        write_varuint(&mut pending_payload, cal_url.len() as u64);
        pending_payload.extend_from_slice(cal_url.as_bytes());
        write_varuint(&mut pending_ops, pending_payload.len() as u64);
        pending_ops.extend_from_slice(&pending_payload);

        let pending_ots = wrap_calendar_response_as_ots(&event_id, &pending_ops);
        let eval_pending = evaluate_ots_proof(&pending_ots, &event_id).expect("valid pending proof");
        assert!(eval_pending.bitcoin_commitments.is_empty());
        assert_eq!(eval_pending.pending_commitments.len(), 1);
        assert_eq!(eval_pending.pending_commitments[0].calendar_url, cal_url);
        assert_eq!(
            eval_pending.pending_commitments[0].commitment.as_slice(),
            &commitment
        );

        // Calendar response returned by GET /timestamp/<hex(commitment)>
        // Include a fork with an extra pending branch to confirm upgrade strips pending branches.
        let mut tail_ops = Vec::new();
        tail_ops.push(0xf1); // Prepend salt2
        write_varuint(&mut tail_ops, salt2.len() as u64);
        tail_ops.extend_from_slice(salt2);
        tail_ops.push(0x08); // SHA-256
        tail_ops.push(0xff); // Fork
        // Branch 1: stray pending attestation
        tail_ops.push(0x00);
        tail_ops.extend_from_slice(&ATTESTATION_PENDING_TAG);
        write_varuint(&mut tail_ops, pending_payload.len() as u64);
        tail_ops.extend_from_slice(&pending_payload);
        // Branch 2: confirmed Bitcoin block 860_000
        tail_ops.push(0x00);
        tail_ops.extend_from_slice(&ATTESTATION_BITCOIN_TAG);
        let mut btc_payload = Vec::new();
        write_varuint(&mut btc_payload, 860_000);
        write_varuint(&mut tail_ops, btc_payload.len() as u64);
        tail_ops.extend_from_slice(&btc_payload);

        let upgraded_ots = upgrade_ots_proof_with_calendar_response(
            &pending_ots,
            &event_id,
            cal_url,
            &commitment,
            &tail_ops,
        )
        .expect("upgrades pending proof");

        let eval_upgraded =
            evaluate_ots_proof(&upgraded_ots, &event_id).expect("valid upgraded proof");
        assert!(eval_upgraded.pending_calendars.is_empty());
        assert!(eval_upgraded.pending_commitments.is_empty());
        assert_eq!(
            eval_upgraded.bitcoin_commitments,
            vec![(860_000, expected_root)]
        );
    }

    #[test]
    fn varuint_rejects_65bit_overflow_and_non_canonical_trailing_zeros() {
        // 0 and u64::MAX decode cleanly.
        let mut zero_reader = SliceReader::new(&[0x00]);
        assert_eq!(zero_reader.read_varuint(), Ok(0));

        let mut max_bytes = Vec::new();
        write_varuint(&mut max_bytes, u64::MAX);
        assert_eq!(max_bytes, [0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01]);
        let mut max_reader = SliceReader::new(&max_bytes);
        assert_eq!(max_reader.read_varuint(), Ok(u64::MAX));

        // 2^64 ([0x80; 9], 0x02) and 2^64 + 1 ([0x81, 0x80..., 0x02]) MUST fail rather than truncating.
        let two_pow_64 = [0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x02];
        assert!(matches!(
            SliceReader::new(&two_pow_64).read_varuint(),
            Err(OtsError::LimitExceeded(_))
        ));

        let two_pow_64_plus_1 = [0x81, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x02];
        assert!(matches!(
            SliceReader::new(&two_pow_64_plus_1).read_varuint(),
            Err(OtsError::LimitExceeded(_))
        ));

        // 11-byte encoding (continuation bit set on 10th byte) MUST fail.
        let eleven_bytes = [0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x01];
        assert!(matches!(
            SliceReader::new(&eleven_bytes).read_varuint(),
            Err(OtsError::LimitExceeded(_))
        ));

        // Non-canonical LEB128 with redundant trailing zero bytes MUST fail.
        for overlong in [
            &[0x80u8, 0x00][..],
            &[0x81u8, 0x00][..],
            &[0x80u8, 0x80, 0x00][..],
            &[0xffu8, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00][..],
        ] {
            assert!(
                matches!(
                    SliceReader::new(overlong).read_varuint(),
                    Err(OtsError::LimitExceeded(_))
                ),
                "non-canonical varuint {overlong:02x?} must be rejected"
            );
        }
    }
}
