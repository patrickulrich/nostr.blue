//! Lazy-loaded WebAssembly Winterfell FRI STARK prover sidecar for SIP-0002 Scruple eCash.
//!
//! Built separately from the main `nostrblue` WASM binary and loaded on demand
//! inside `public/scruple-prover-worker.js` so users who never enable Scruple
//! pay zero initial download or memory cost, and STARK proving (~2–8s) never
//! blocks the browser UI thread.

use base64::engine::general_purpose::STANDARD as BASE64_STD;
use base64::Engine;
use scruple_cash_core::{Hash32, TREE_DEPTH};
use scruple_cash_zk::{
    prove_swap_melt, verify_swap_melt, InputNoteWitness, OutputNoteWitness, StarkProofBytes,
    SwapMeltPublicInputs, SwapMeltWitness,
};
use serde::Deserialize;
use wasm_bindgen::prelude::*;
use zeroize::Zeroize;

fn js_err(msg: impl ToString) -> JsValue {
    JsValue::from_str(&msg.to_string())
}

fn decode_hex_32(s: &str, label: &str) -> Result<Hash32, String> {
    let bytes = hex::decode(s.trim()).map_err(|e| format!("invalid {label} hex: {e}"))?;
    bytes
        .try_into()
        .map_err(|_| format!("invalid {label} length (expected 32 bytes)"))
}

#[derive(Deserialize)]
struct InputWitnessDto {
    secret_hex: String,
    amount: u64,
    leaf_index: u32,
    merkle_path_hex: Vec<String>,
}

#[derive(Deserialize)]
struct OutputWitnessDto {
    out_note_id_hex: String,
    out_amount: u64,
    out_lock_hash_hex: String,
}

#[derive(Deserialize)]
struct ProveSwapMeltRequestDto {
    federation_id_hex: String,
    in_tree_id: u32,
    out_tree_id: u32,
    anchor_root_hex: String,
    nullifiers_hex: Vec<String>,
    out_commitments_hex: Vec<String>,
    in_lock_hashes_hex: Vec<String>,
    melt_amount: u64,
    fee: u64,
    bind_digest_hex: String,
    inputs: Vec<InputWitnessDto>,
    outputs: Vec<OutputWitnessDto>,
}

fn parse_public_inputs(req: &ProveSwapMeltRequestDto) -> Result<SwapMeltPublicInputs, String> {
    let mut nullifiers = Vec::with_capacity(req.nullifiers_hex.len());
    for h in &req.nullifiers_hex {
        nullifiers.push(decode_hex_32(h, "nullifier")?);
    }
    let mut out_commitments = Vec::with_capacity(req.out_commitments_hex.len());
    for h in &req.out_commitments_hex {
        out_commitments.push(decode_hex_32(h, "out_commitment")?);
    }
    let mut in_lock_hashes = Vec::with_capacity(req.in_lock_hashes_hex.len());
    for h in &req.in_lock_hashes_hex {
        in_lock_hashes.push(decode_hex_32(h, "in_lock_hash")?);
    }
    Ok(SwapMeltPublicInputs {
        federation_id: decode_hex_32(&req.federation_id_hex, "federation_id")?,
        in_tree_id: req.in_tree_id,
        out_tree_id: req.out_tree_id,
        anchor_root: decode_hex_32(&req.anchor_root_hex, "anchor_root")?,
        nullifiers,
        out_commitments,
        in_lock_hashes,
        melt_amount: req.melt_amount,
        fee: req.fee,
        bind_digest: decode_hex_32(&req.bind_digest_hex, "bind_digest")?,
    })
}

/// Generate a SIP-0002 Winterfell FRI STARK proof for a swap or melt,
/// returning the raw proof encoded as standard Base64.
#[wasm_bindgen]
pub fn prove_swap_melt_json(payload_json: &str) -> Result<String, JsValue> {
    let mut req: ProveSwapMeltRequestDto =
        serde_json::from_str(payload_json).map_err(|e| js_err(format!("invalid JSON: {e}")))?;
    let pub_inputs = parse_public_inputs(&req).map_err(js_err)?;

    let mut inputs = Vec::with_capacity(req.inputs.len());
    for mut inp in std::mem::take(&mut req.inputs) {
        let mut path = Vec::with_capacity(inp.merkle_path_hex.len());
        for s in inp.merkle_path_hex {
            path.push(decode_hex_32(&s, "merkle_sibling").map_err(js_err)?);
        }
        let merkle_path: [Hash32; TREE_DEPTH] = path
            .try_into()
            .map_err(|_| js_err(format!("expected {TREE_DEPTH} merkle siblings")))?;
        let secret_res = decode_hex_32(&inp.secret_hex, "input.secret");
        inp.secret_hex.zeroize();
        let secret = secret_res.map_err(js_err)?;
        inputs.push(InputNoteWitness {
            secret,
            amount: inp.amount,
            leaf_index: inp.leaf_index,
            merkle_path,
        });
    }

    let mut outputs = Vec::with_capacity(req.outputs.len());
    for out in std::mem::take(&mut req.outputs) {
        outputs.push(OutputNoteWitness {
            out_note_id: decode_hex_32(&out.out_note_id_hex, "output.out_note_id")
                .map_err(js_err)?,
            out_amount: out.out_amount,
            out_lock_hash: decode_hex_32(&out.out_lock_hash_hex, "output.out_lock_hash")
                .map_err(js_err)?,
        });
    }

    let mut witness = SwapMeltWitness { inputs, outputs };
    let prove_res = prove_swap_melt(&pub_inputs, &witness);
    // Immediately zeroize every input note secret in WASM linear memory regardless of prove outcome.
    for inp in &mut witness.inputs {
        inp.secret.zeroize();
    }
    let proof = prove_res.map_err(js_err)?;
    Ok(BASE64_STD.encode(proof.as_bytes()))
}

/// Verify a SIP-0002 Winterfell FRI STARK proof against JSON public inputs.
#[wasm_bindgen]
pub fn verify_swap_melt_json(payload_json: &str, stark_proof_b64: &str) -> Result<bool, JsValue> {
    let req: ProveSwapMeltRequestDto =
        serde_json::from_str(payload_json).map_err(|e| js_err(format!("invalid JSON: {e}")))?;
    let pub_inputs = parse_public_inputs(&req).map_err(js_err)?;
    let proof_bytes = BASE64_STD
        .decode(stark_proof_b64.trim())
        .map_err(|e| js_err(format!("invalid base64 proof: {e}")))?;
    Ok(verify_swap_melt(&pub_inputs, &StarkProofBytes(proof_bytes)).is_ok())
}
