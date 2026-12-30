//! Platform-agnostic async traits for HTTP transport, encrypted persistence,
//! STARK proving, and wall-clock timestamps.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::error::ScrupleResult;

/// Raw HTTP response returned by [`ScrupleTransport`].
#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

/// Transport-layer error distinguishing Web CORS blocks from generic network failures.
#[derive(Debug, Clone, thiserror::Error)]
pub enum TransportError {
    #[error("CORS blocked request to {url}: {detail}")]
    CorsBlocked { url: String, detail: String },

    #[error("network request failed: {0}")]
    Network(String),

    #[error("request timed out: {0}")]
    Timeout(String),
}

/// Platform HTTP transport (backed by `platform::http::http_client()` in `nostr.blue`).
#[async_trait(?Send)]
pub trait ScrupleTransport {
    async fn get(&self, url: &str) -> Result<HttpResponse, TransportError>;
    async fn post_json(&self, url: &str, body_json: &str) -> Result<HttpResponse, TransportError>;

    /// Optional unpooled privacy-isolated GET for SIP-0002 §8.5 subtree fetches.
    async fn privacy_get(&self, url: &str) -> Result<HttpResponse, TransportError> {
        self.get(url).await
    }

    /// Optional unpooled privacy-isolated POST for SIP-0002 §8.5 `/v1/checkstate` & `/v1/restore`.
    async fn privacy_post_json(
        &self,
        url: &str,
        body_json: &str,
    ) -> Result<HttpResponse, TransportError> {
        self.post_json(url, body_json).await
    }

    /// Optional DNS SSRF verification before fetching an untrusted gateway URL on native builds.
    async fn verify_untrusted_gateway_dns(&self, _url: &str) -> Result<(), String> {
        Ok(())
    }

    /// Optional bounded async delay used for multi-guardian BFT propagation backoff.
    /// Defaults to a no-op so deterministic unit tests run without wall-clock sleeps.
    async fn sleep_ms(&self, _ms: u64) {}
}

/// Encrypted key-value persistence backend (IndexedDB on Web, atomic `.enc` file on Native).
#[async_trait(?Send)]
pub trait ScrupleStorage {
    async fn load_blob(&self, key: &str) -> ScrupleResult<Option<Vec<u8>>>;
    async fn save_blob(&self, key: &str, data: &[u8]) -> ScrupleResult<()>;
    async fn delete_blob(&self, key: &str) -> ScrupleResult<()>;

    /// Optional backup blob reader (`.enc.bak` on Native, backup key in IndexedDB on Web)
    /// used when primary `load_blob` fails I/O, truncation, or AEAD authentication.
    async fn load_backup_blob(&self, _key: &str) -> ScrupleResult<Option<Vec<u8>>> {
        Ok(None)
    }

    /// Repair the primary blob after recovering cleanly from backup WITHOUT rotating the
    /// corrupted primary over the known-good backup.
    async fn repair_primary_blob(&self, key: &str, data: &[u8]) -> ScrupleResult<()> {
        self.save_blob(key, data).await
    }

    /// Returns `true` when another browser tab bumped the IndexedDB revision counter for
    /// `owner_pubkey`'s vaults since this host last loaded or saved them.
    async fn has_external_revision_bump(&self, _owner_pubkey: &str) -> bool {
        false
    }

    /// Atomically promote verified staged restore blobs into live vault keys (preserving `.bak`).
    async fn promote_staged_vault_blobs(
        &self,
        owner_pubkey: &str,
        ecash_live_key: &str,
        ecash_stage_key: &str,
        onchain_live_key: &str,
        onchain_stage_key: &str,
    ) -> ScrupleResult<()> {
        let ecash_bytes = self
            .load_blob(ecash_stage_key)
            .await?
            .ok_or_else(|| crate::ScrupleError::Storage("Staged eCash restore blob missing".into()))?;
        let onchain_bytes = self
            .load_blob(onchain_stage_key)
            .await?
            .ok_or_else(|| crate::ScrupleError::Storage("Staged L1 restore blob missing".into()))?;
        self.save_blob(ecash_live_key, &ecash_bytes).await?;
        self.save_blob(onchain_live_key, &onchain_bytes).await?;
        self.cleanup_staged_restore_blobs(owner_pubkey, ecash_stage_key, onchain_stage_key)
            .await;
        Ok(())
    }

    /// Remove uncommitted restore staging blobs without touching live `.enc` or `.bak`.
    async fn cleanup_staged_restore_blobs(
        &self,
        _owner_pubkey: &str,
        ecash_stage_key: &str,
        onchain_stage_key: &str,
    ) {
        let _ = self.delete_blob(ecash_stage_key).await;
        let _ = self.delete_blob(onchain_stage_key).await;
    }

    /// Reconcile any interrupted restore staging blobs before opening live vaults.
    async fn reconcile_orphaned_restore_staging(&self, owner_pubkey: &str) {
        let pk = owner_pubkey.trim().to_ascii_lowercase();
        if pk.is_empty() {
            return;
        }
        let ecash_stage = format!("scruple_ecash_restore_stage_{pk}");
        let onchain_stage = format!("scruple_onchain_restore_stage_{pk}");
        self.cleanup_staged_restore_blobs(&pk, &ecash_stage, &onchain_stage)
            .await;
    }
}

/// Wall-clock Unix timestamp provider (backed by `platform::timestamp::now_secs()`).
pub trait ScrupleClock {
    fn now_secs(&self) -> u64;
}

/// Serializable witness payload for one input note passed to [`StarkProverBackend`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StarkInputWitnessDto {
    pub secret_hex: String,
    pub amount: u64,
    pub leaf_index: u32,
    pub merkle_path_hex: Vec<String>,
}

/// Serializable witness payload for one output note passed to [`StarkProverBackend`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StarkOutputWitnessDto {
    pub out_note_id_hex: String,
    pub out_amount: u64,
    pub out_lock_hash_hex: String,
}

/// Complete JSON-serializable STARK proving request matching `crates/scruple-wasm`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StarkProveRequest {
    pub federation_id_hex: String,
    pub in_tree_id: u32,
    pub out_tree_id: u32,
    pub anchor_root_hex: String,
    pub nullifiers_hex: Vec<String>,
    pub out_commitments_hex: Vec<String>,
    pub in_lock_hashes_hex: Vec<String>,
    pub melt_amount: u64,
    pub fee: u64,
    pub bind_digest_hex: String,
    pub inputs: Vec<StarkInputWitnessDto>,
    pub outputs: Vec<StarkOutputWitnessDto>,
}

/// Pluggable Winterfell FRI STARK prover backend:
/// - Desktop / FOSS Android: [`NativeStarkProver`] (`spawn_blocking` around `scruple-cash-zk`)
/// - Web WASM: lazy Web Worker calling `public/scruple-worker.js` (`crates/scruple-wasm`)
#[async_trait(?Send)]
pub trait StarkProverBackend {
    /// Generate a SIP-0002 STARK proof and return it encoded as standard Base64.
    async fn prove_swap_melt(&self, request: &StarkProveRequest) -> ScrupleResult<String>;
}

/// Direct in-process native Winterfell FRI STARK prover (enabled via `native-prover` feature).
#[cfg(feature = "native-prover")]
#[derive(Debug, Clone, Default)]
pub struct NativeStarkProver;

#[cfg(feature = "native-prover")]
impl NativeStarkProver {
    pub fn prove_sync(request: &StarkProveRequest) -> ScrupleResult<String> {
        use base64::engine::general_purpose::STANDARD as BASE64_STD;
        use base64::Engine;
        use scruple_cash_core::{Hash32, TREE_DEPTH};
        use scruple_cash_zk::{
            prove_swap_melt, InputNoteWitness, OutputNoteWitness, SwapMeltPublicInputs,
            SwapMeltWitness,
        };

        let decode32 = |s: &str, label: &str| -> ScrupleResult<Hash32> {
            let b = hex::decode(s.trim())
                .map_err(|e| crate::ScrupleError::Prover(format!("invalid {label} hex: {e}")))?;
            b.try_into().map_err(|_| {
                crate::ScrupleError::Prover(format!("invalid {label} length (expected 32B)"))
            })
        };

        let mut nullifiers = Vec::with_capacity(request.nullifiers_hex.len());
        for h in &request.nullifiers_hex {
            nullifiers.push(decode32(h, "nullifier")?);
        }
        let mut out_commitments = Vec::with_capacity(request.out_commitments_hex.len());
        for h in &request.out_commitments_hex {
            out_commitments.push(decode32(h, "out_commitment")?);
        }
        let mut in_lock_hashes = Vec::with_capacity(request.in_lock_hashes_hex.len());
        for h in &request.in_lock_hashes_hex {
            in_lock_hashes.push(decode32(h, "in_lock_hash")?);
        }
        let pub_inputs = SwapMeltPublicInputs {
            federation_id: decode32(&request.federation_id_hex, "federation_id")?,
            in_tree_id: request.in_tree_id,
            out_tree_id: request.out_tree_id,
            anchor_root: decode32(&request.anchor_root_hex, "anchor_root")?,
            nullifiers,
            out_commitments,
            in_lock_hashes,
            melt_amount: request.melt_amount,
            fee: request.fee,
            bind_digest: decode32(&request.bind_digest_hex, "bind_digest")?,
        };

        let mut inputs = Vec::with_capacity(request.inputs.len());
        for inp in &request.inputs {
            let mut path = Vec::with_capacity(inp.merkle_path_hex.len());
            for s in &inp.merkle_path_hex {
                path.push(decode32(s, "merkle_sibling")?);
            }
            let merkle_path: [Hash32; TREE_DEPTH] = path.try_into().map_err(|_| {
                crate::ScrupleError::Prover(format!("expected {TREE_DEPTH} merkle siblings"))
            })?;
            inputs.push(InputNoteWitness {
                secret: decode32(&inp.secret_hex, "input.secret")?,
                amount: inp.amount,
                leaf_index: inp.leaf_index,
                merkle_path,
            });
        }

        let mut outputs = Vec::with_capacity(request.outputs.len());
        for out in &request.outputs {
            outputs.push(OutputNoteWitness {
                out_note_id: decode32(&out.out_note_id_hex, "output.out_note_id")?,
                out_amount: out.out_amount,
                out_lock_hash: decode32(&out.out_lock_hash_hex, "output.out_lock_hash")?,
            });
        }

        let mut witness = SwapMeltWitness { inputs, outputs };
        let proof_res = prove_swap_melt(&pub_inputs, &witness);
        {
            use zeroize::Zeroize;
            for inp in &mut witness.inputs {
                inp.secret.zeroize();
            }
        }
        let proof = proof_res.map_err(|e| crate::ScrupleError::Prover(e.to_string()))?;
        Ok(BASE64_STD.encode(proof.as_bytes()))
    }
}

#[cfg(feature = "native-prover")]
#[async_trait(?Send)]
impl StarkProverBackend for NativeStarkProver {
    async fn prove_swap_melt(&self, request: &StarkProveRequest) -> ScrupleResult<String> {
        Self::prove_sync(request)
    }
}
