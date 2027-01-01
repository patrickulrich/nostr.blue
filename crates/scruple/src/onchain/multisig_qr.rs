//! Post-quantum SQIsign cryptography bridge for `xslms1:` multisig QR ceremonies,
//! `PartialTx` <-> `CosignRequestWirePayload` conversion, `MultisigVault` import/export,
//! and strictly volatile RAM-only paper-backup keys (`EphemeralBackupKey`).
//!
//! All binary wire framing, base64url, BLAKE3 integrity tags, PoP digest builders,
//! `vault_security_code`, and `ChunkedQrAssembler` live in the zero-PQ-crypto module
//! `nostrblue_protocol::nips::scruple_multisig_qr`.

use std::fmt;

pub use nostrblue_protocol::nips::scruple_multisig_qr::{
    chunked_qr_transfer_id, classify_xslms_qr, encode_chunked_qr, encode_qr_frames,
    key_share_pop_digest, key_share_pop_digest_v2, response_pop_digest, response_pop_digest_v2,
    response_pop_digest_v3, sanitize_label, validate_callback_url, validate_label,
    vault_security_code as proto_vault_security_code, ChunkedQrAssembler, ChunkedQrProgress,
    CosignRequestWirePayload, FinalVaultPayload, KeySharePayload, LanHandoffPointer,
    MultisigQrError, MultisigQrKind, MultisigQrMessage, PairingInvite, PairingResponse,
    PopMetadataAuth, VaultCosignerEntry, WireMultisigDescriptor, WireOutPoint, WireOutput,
    WirePartialInput, WirePartialSig, WirePartialTx, WireUtxo, DEFAULT_QR_CHUNK_CHARS,
    MAX_SINGLE_QR_CHARS, XSLMS_VERSION, XSLMS_VERSION_KEY_SHARE_V2, XSLMS_VERSION_POOL,
    XSLMS_VERSION_POP_V3,
};
use nostrblue_protocol::scruple_types::{
    CosignerRole as ProtoCosignerRole, Network as ProtoNetwork,
};
use scruple_cash_core::{
    derive_child_seed, generate_keypair_from_seed, generate_mnemonic_24, mnemonic_to_master_seed,
    parse_mnemonic_24, validate_public_key_curve, verify_signature, Hash32, Network, PK_LEN,
    SIG_LEN,
};
use zeroize::{Zeroize, Zeroizing};

use crate::error::{ScrupleError, ScrupleResult};
use crate::onchain::hd::derive_multisig_pubkey;
use crate::onchain::multisig::{
    CosignerRole, MultisigDescriptor, MultisigVault, PartialInput, PartialSig, PartialTx,
};
use crate::onchain::tx::{sign_message_checked, OutPoint, Output, Utxo};

pub fn proto_network_from_core(net: Network) -> ProtoNetwork {
    match net {
        Network::Mainnet => ProtoNetwork::Mainnet,
        Network::Testnet => ProtoNetwork::Testnet,
        Network::Devnet => ProtoNetwork::Devnet,
    }
}

pub fn core_network_from_proto(net: ProtoNetwork) -> Network {
    match net {
        ProtoNetwork::Mainnet => Network::Mainnet,
        ProtoNetwork::Testnet => Network::Testnet,
        ProtoNetwork::Devnet => Network::Devnet,
    }
}

pub fn proto_role_from_onchain(role: CosignerRole) -> ProtoCosignerRole {
    match role {
        CosignerRole::Desktop => ProtoCosignerRole::Desktop,
        CosignerRole::Phone => ProtoCosignerRole::Phone,
        CosignerRole::OfflineBackup => ProtoCosignerRole::OfflineBackup,
        CosignerRole::Other => ProtoCosignerRole::Other,
    }
}

pub fn onchain_role_from_proto(role: ProtoCosignerRole) -> CosignerRole {
    match role {
        ProtoCosignerRole::Desktop => CosignerRole::Desktop,
        ProtoCosignerRole::Phone => CosignerRole::Phone,
        ProtoCosignerRole::OfflineBackup => CosignerRole::OfflineBackup,
        ProtoCosignerRole::Other => CosignerRole::Other,
    }
}

/// Sign a v2 metadata-bound standalone `KeySharePayload` (`xslms1:k:`).
pub fn create_signed_key_share(
    network: Network,
    role: ProtoCosignerRole,
    label: String,
    pubkey: [u8; PK_LEN],
    sk: &[u8],
) -> ScrupleResult<KeySharePayload> {
    let clean_label = sanitize_label(&label);
    validate_label(&clean_label).map_err(|e| ScrupleError::InvalidArgument(e.to_string()))?;
    let proto_net = proto_network_from_core(network);
    let digest = key_share_pop_digest_v2(proto_net, &pubkey, role, &clean_label);
    let pop_sig = sign_message_checked(&pubkey, sk, &digest)
        .map_err(|e| ScrupleError::Crypto(format!("KeyShare PoP signing failed: {e}")))?;
    Ok(KeySharePayload {
        version: XSLMS_VERSION_KEY_SHARE_V2,
        network: proto_net,
        cosigner_role: role,
        cosigner_label: clean_label,
        cosigner_pubkey: pubkey,
        pop_sig,
    })
}

/// Verify a standalone `KeySharePayload` (`xslms1:k:`) supporting v2 (metadata-bound) and
/// legacy v1 payloads without downgrade (distinct BLAKE3 domains).
pub fn verify_key_share_compat(
    ks: &KeySharePayload,
    expected_network: Network,
) -> ScrupleResult<PopMetadataAuth> {
    validate_label(&ks.cosigner_label).map_err(|e| ScrupleError::InvalidArgument(e.to_string()))?;
    let exp_net = proto_network_from_core(expected_network);
    if ks.network != exp_net {
        return Err(ScrupleError::NetworkMismatch {
            expected: expected_network.to_string(),
            actual: format!("{:?}", ks.network),
        });
    }
    validate_public_key_curve(&ks.cosigner_pubkey)
        .map_err(|_| ScrupleError::Crypto("invalid SQIsign public key curve".into()))?;
    match ks.version {
        XSLMS_VERSION_KEY_SHARE_V2 => {
            let digest = key_share_pop_digest_v2(
                ks.network,
                &ks.cosigner_pubkey,
                ks.cosigner_role,
                &ks.cosigner_label,
            );
            verify_signature(&ks.cosigner_pubkey, &digest, &ks.pop_sig).map_err(|_| {
                ScrupleError::Crypto("KeyShare v2 proof-of-possession verification failed".into())
            })?;
            Ok(PopMetadataAuth::Authenticated)
        }
        XSLMS_VERSION => {
            let digest = key_share_pop_digest(ks.network, &ks.cosigner_pubkey);
            verify_signature(&ks.cosigner_pubkey, &digest, &ks.pop_sig).map_err(|_| {
                ScrupleError::Crypto("KeyShare v1 proof-of-possession verification failed".into())
            })?;
            Ok(PopMetadataAuth::UnauthenticatedLegacy)
        }
        other => Err(ScrupleError::InvalidArgument(format!(
            "unsupported KeyShare version {other}"
        ))),
    }
}

/// Sign a v3 metadata-bound `PairingResponse` (`xslms1:r:`) covering `(network, session_id,
/// initiator_pubkey, cosigner_role, sanitized cosigner_label, extra_pubkeys)`.
#[allow(clippy::too_many_arguments)]
pub fn create_signed_pairing_response(
    network: Network,
    session_id: [u8; 8],
    initiator_pubkey: &[u8; PK_LEN],
    role: ProtoCosignerRole,
    label: String,
    pubkey0: [u8; PK_LEN],
    sk0: &[u8],
    extra_pubkeys: Vec<[u8; PK_LEN]>,
) -> ScrupleResult<PairingResponse> {
    if session_id == [0u8; 8] {
        return Err(ScrupleError::InvalidArgument(
            "pairing response session_id must be non-zero".into(),
        ));
    }
    let clean_label = sanitize_label(&label);
    validate_label(&clean_label).map_err(|e| ScrupleError::InvalidArgument(e.to_string()))?;
    let proto_net = proto_network_from_core(network);
    let digest = response_pop_digest_v3(
        proto_net,
        &session_id,
        initiator_pubkey,
        &pubkey0,
        role,
        &clean_label,
        &extra_pubkeys,
    );
    let pop_sig = sign_message_checked(&pubkey0, sk0, &digest)
        .map_err(|e| ScrupleError::Crypto(format!("PairingResponse PoP signing failed: {e}")))?;
    let resp = PairingResponse {
        version: XSLMS_VERSION_POP_V3,
        network: proto_net,
        session_id,
        cosigner_role: role,
        cosigner_label: clean_label,
        cosigner_pubkey: pubkey0,
        pop_sig,
        extra_pubkeys,
    };
    resp.validate_structure()
        .map_err(|e| ScrupleError::InvalidArgument(e.to_string()))?;
    Ok(resp)
}

/// Cryptographically verify a `PairingResponse` (`xslms1:r:`) in strict M9/L4 order:
/// 1. Structural / network / session / self-pairing (`pk0 != initiator_pk`) checks first
/// 2. `validate_public_key_curve(pk0)`
/// 3. SQIsign PoP signature verification (v3 metadata-bound, or legacy v1/v2 without downgrade)
/// 4. ONLY AFTER PoP passes: `validate_public_key_curve` on every `extra_pubkeys` entry
pub fn verify_pairing_response_compat(
    resp: &PairingResponse,
    expected_network: Network,
    expected_session_id: &[u8; 8],
    initiator_pubkey: &[u8; PK_LEN],
) -> ScrupleResult<PopMetadataAuth> {
    resp.validate_structure()
        .map_err(|e| ScrupleError::InvalidArgument(e.to_string()))?;
    let exp_net = proto_network_from_core(expected_network);
    if resp.network != exp_net {
        return Err(ScrupleError::NetworkMismatch {
            expected: expected_network.to_string(),
            actual: format!("{:?}", resp.network),
        });
    }
    if &resp.session_id != expected_session_id {
        return Err(ScrupleError::InvalidArgument(
            "session mismatch: QR code belongs to a different pairing session".into(),
        ));
    }
    if &resp.cosigner_pubkey == initiator_pubkey {
        return Err(ScrupleError::InvalidArgument(
            "cosigner public key matches the initiator key (self-pairing rejected)".into(),
        ));
    }

    // 2. Index-0 curve check BEFORE PoP verification
    validate_public_key_curve(&resp.cosigner_pubkey)
        .map_err(|_| ScrupleError::Crypto("invalid cosigner index-0 SQIsign curve".into()))?;

    // 3. Strict wire-version PoP verification BEFORE iterating `extra_pubkeys` curve checks
    //    (zero downgrade across v3 / v2 / v1; `W1-P1-15`).
    let (expected_digest, auth) = match resp.version {
        XSLMS_VERSION_POP_V3 => (
            response_pop_digest_v3(
                resp.network,
                &resp.session_id,
                initiator_pubkey,
                &resp.cosigner_pubkey,
                resp.cosigner_role,
                &resp.cosigner_label,
                &resp.extra_pubkeys,
            ),
            PopMetadataAuth::Authenticated,
        ),
        XSLMS_VERSION_POOL => (
            response_pop_digest_v2(
                resp.network,
                &resp.session_id,
                initiator_pubkey,
                &resp.cosigner_pubkey,
                &resp.extra_pubkeys,
            ),
            PopMetadataAuth::UnauthenticatedLegacy,
        ),
        XSLMS_VERSION => {
            if !resp.extra_pubkeys.is_empty() {
                return Err(ScrupleError::InvalidArgument(
                    "v1 pairing response must not include extra_pubkeys".into(),
                ));
            }
            (
                response_pop_digest(
                    resp.network,
                    &resp.session_id,
                    initiator_pubkey,
                    &resp.cosigner_pubkey,
                ),
                PopMetadataAuth::UnauthenticatedLegacy,
            )
        }
        other => {
            return Err(ScrupleError::InvalidArgument(format!(
                "unsupported pairing response version {other}"
            )));
        }
    };
    verify_signature(&resp.cosigner_pubkey, &expected_digest, &resp.pop_sig).map_err(|_| {
        ScrupleError::Crypto("proof-of-possession signature verification failed".into())
    })?;

    // 4. Curve-validate every extra keypool pubkey ONLY after PoP succeeded.
    for pk in &resp.extra_pubkeys {
        validate_public_key_curve(pk)
            .map_err(|_| ScrupleError::Crypto("invalid extra keypool SQIsign curve".into()))?;
    }
    Ok(auth)
}

/// Validate structural constraints and supersingular curve membership for every pubkey
/// inside a `FinalVaultPayload` (`xslms1:v:`).
pub fn validate_final_vault_pubkeys(payload: &FinalVaultPayload) -> ScrupleResult<()> {
    payload
        .validate()
        .map_err(|e| ScrupleError::InvalidArgument(e.to_string()))?;
    for c in &payload.cosigners {
        validate_public_key_curve(&c.pubkey)
            .map_err(|_| ScrupleError::Crypto("invalid cosigner index-0 SQIsign curve".into()))?;
    }
    for c in &payload.cosigners {
        for pk in &c.extra_pubkeys {
            validate_public_key_curve(pk).map_err(|_| {
                ScrupleError::Crypto("invalid cosigner keypool SQIsign curve".into())
            })?;
        }
        for pk in &c.backup_reserve {
            validate_public_key_curve(pk).map_err(|_| {
                ScrupleError::Crypto("invalid cosigner backup reserve SQIsign curve".into())
            })?;
        }
    }
    Ok(())
}

/// Convert a verified `FinalVaultPayload` (`xslms1:v:`) into a validated persisted `MultisigVault`.
pub fn multisig_vault_from_final_payload(
    payload: &FinalVaultPayload,
    expected_network: Network,
    created_at: u64,
) -> ScrupleResult<MultisigVault> {
    let exp_net = proto_network_from_core(expected_network);
    if payload.network != exp_net {
        return Err(ScrupleError::NetworkMismatch {
            expected: expected_network.to_string(),
            actual: format!("{:?}", payload.network),
        });
    }
    validate_final_vault_pubkeys(payload)?;
    let cosigners = payload
        .cosigners
        .iter()
        .map(|c| {
            let pool = c.full_pool();
            let reserve = (!c.backup_reserve.is_empty()).then(|| c.backup_reserve.clone());
            (
                c.label.clone(),
                onchain_role_from_proto(c.role),
                pool,
                reserve,
            )
        })
        .collect();
    MultisigVault::new_with_pools(
        payload.vault_name.clone(),
        payload.threshold,
        payload.account,
        cosigners,
        created_at,
    )
}

/// Build a canonical `FinalVaultPayload` (`xslms1:v:`) from a local `MultisigVault`.
/// When `compact == true`, strips `backup_reserve` so animated QR transfer stays short.
pub fn final_payload_from_multisig_vault(
    vault: &MultisigVault,
    network: Network,
    session_id: [u8; 8],
    compact: bool,
) -> ScrupleResult<FinalVaultPayload> {
    let mut entries = Vec::with_capacity(vault.cosigners.len());
    for c in &vault.cosigners {
        let pool = c.decode_pubkey_pool()?;
        let (&pk0, extra) = pool
            .split_first()
            .ok_or_else(|| ScrupleError::InvalidArgument("empty cosigner pubkey pool".into()))?;
        let reserve = if compact {
            Vec::new()
        } else {
            c.decode_backup_reserve()?
        };
        entries.push(VaultCosignerEntry {
            role: proto_role_from_onchain(c.role),
            label: sanitize_label(&c.label),
            pubkey: pk0,
            extra_pubkeys: extra.to_vec(),
            backup_reserve: reserve,
        });
    }
    FinalVaultPayload::new_with_account(
        proto_network_from_core(network),
        session_id,
        vault.threshold,
        sanitize_label(&vault.name),
        vault.account,
        entries,
    )
    .map_err(|e| ScrupleError::InvalidArgument(e.to_string()))
}

/// Convert a validated `PartialTx` into its compact `xslms1:p:` wire payload.
pub fn cosign_request_from_partial_tx(
    network: Network,
    partial_tx: &PartialTx,
) -> ScrupleResult<CosignRequestWirePayload> {
    partial_tx.validate()?;
    let multisig_descriptors = partial_tx
        .multisig_descriptors
        .iter()
        .map(|d| WireMultisigDescriptor {
            threshold: d.threshold,
            pubkeys: d.pubkeys.clone(),
        })
        .collect();
    let spent_inputs = partial_tx
        .spent_inputs
        .iter()
        .map(|inp| WirePartialInput {
            outpoint: WireOutPoint {
                height: inp.outpoint.height,
                tx_index: inp.outpoint.tx_index,
                out_index: inp.outpoint.out_index,
            },
            utxo: WireUtxo {
                txid: inp.utxo.txid,
                output: WireOutput {
                    addr_version: inp.utxo.output.addr_version,
                    addr_hash: inp.utxo.output.addr_hash,
                    amount: inp.utxo.output.amount,
                },
                is_coinbase: inp.utxo.is_coinbase,
            },
        })
        .collect();
    let outputs = partial_tx
        .outputs
        .iter()
        .map(|o| WireOutput {
            addr_version: o.addr_version,
            addr_hash: o.addr_hash,
            amount: o.amount,
        })
        .collect();
    let mut signatures = Vec::with_capacity(partial_tx.signatures.len());
    for ps in &partial_tx.signatures {
        let Ok(ah_raw) = hex::decode(ps.addr_hash_hex.trim()) else {
            continue;
        };
        let Ok(pk_raw) = hex::decode(ps.pubkey_hex.trim()) else {
            continue;
        };
        let Ok(sig_raw) = hex::decode(ps.sig_hex.trim()) else {
            continue;
        };
        let (Ok(addr_hash), Ok(pubkey), Ok(sig)) = (
            TryInto::<Hash32>::try_into(ah_raw),
            TryInto::<[u8; PK_LEN]>::try_into(pk_raw),
            TryInto::<[u8; SIG_LEN]>::try_into(sig_raw),
        ) else {
            continue;
        };
        signatures.push(WirePartialSig {
            addr_hash,
            pubkey,
            sig,
        });
    }
    Ok(CosignRequestWirePayload {
        network: proto_network_from_core(network),
        partial_tx: WirePartialTx {
            spent_inputs,
            outputs,
            multisig_descriptors,
            signatures,
        },
    })
}

/// Convert a decoded `CosignRequestWirePayload` (`xslms1:p:`) back into a validated `PartialTx`.
pub fn partial_tx_from_cosign_request(
    payload: &CosignRequestWirePayload,
    expected_network: Network,
) -> ScrupleResult<PartialTx> {
    let exp_net = proto_network_from_core(expected_network);
    if payload.network != exp_net {
        return Err(ScrupleError::NetworkMismatch {
            expected: expected_network.to_string(),
            actual: format!("{:?}", payload.network),
        });
    }
    let multisig_descriptors = payload
        .partial_tx
        .multisig_descriptors
        .iter()
        .map(|d| MultisigDescriptor::new(d.threshold, d.pubkeys.clone()))
        .collect::<ScrupleResult<Vec<_>>>()?;
    let spent_inputs = payload
        .partial_tx
        .spent_inputs
        .iter()
        .map(|inp| PartialInput {
            outpoint: OutPoint {
                height: inp.outpoint.height,
                tx_index: inp.outpoint.tx_index,
                out_index: inp.outpoint.out_index,
            },
            utxo: Utxo {
                txid: inp.utxo.txid,
                output: Output {
                    addr_version: inp.utxo.output.addr_version,
                    addr_hash: inp.utxo.output.addr_hash,
                    amount: inp.utxo.output.amount,
                },
                is_coinbase: inp.utxo.is_coinbase,
            },
        })
        .collect();
    let outputs = payload
        .partial_tx
        .outputs
        .iter()
        .map(|o| Output {
            addr_version: o.addr_version,
            addr_hash: o.addr_hash,
            amount: o.amount,
        })
        .collect();
    let signatures = payload
        .partial_tx
        .signatures
        .iter()
        .map(|ps| PartialSig {
            addr_hash_hex: hex::encode(ps.addr_hash),
            pubkey_hex: hex::encode(ps.pubkey),
            sig_hex: hex::encode(ps.sig),
        })
        .collect();
    let partial = PartialTx {
        spent_inputs,
        outputs,
        multisig_descriptors,
        signatures,
    };
    partial.validate()?;
    Ok(partial)
}

// ---------------------------------------------------------------------------
// Strictly Volatile RAM-Only Paper Backup Key (NEVER persisted, NEVER cloned)
// ---------------------------------------------------------------------------

/// Strictly volatile offline paper-backup key generated in worker RAM during vault setup.
///
/// Security invariants:
/// - Does NOT implement `Serialize`, `Deserialize`, or `Clone`.
/// - Custom `Debug` redacts the 24-word recovery phrase (`"<redacted>"`).
/// - `Drop` explicitly zeroizes the recovery phrase buffer.
/// - Secret keys derived for pool generation are immediately zeroized before returning.
pub struct EphemeralBackupKey {
    id: String,
    mnemonic: Zeroizing<String>,
    pubkey: [u8; PK_LEN],
    verify_word_indices: [usize; 3],
}

impl fmt::Debug for EphemeralBackupKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EphemeralBackupKey")
            .field("id", &self.id)
            .field("mnemonic", &"<redacted>")
            .field("pubkey_prefix", &hex::encode(&self.pubkey[..6]))
            .finish()
    }
}

impl Drop for EphemeralBackupKey {
    fn drop(&mut self) {
        self.mnemonic.zeroize();
    }
}

impl EphemeralBackupKey {
    /// Generate a fresh volatile 24-word offline paper-backup key from OS CSPRNG entropy.
    pub fn generate_random() -> ScrupleResult<Self> {
        let mnemonic = generate_mnemonic_24()
            .map_err(|e| ScrupleError::Crypto(format!("failed generating backup mnemonic: {e}")))?;
        let phrase = Zeroizing::new(mnemonic.to_string());
        let seed = mnemonic_to_master_seed(&mnemonic, "");
        let child_seed = Zeroizing::new(derive_child_seed(&seed, 0));
        let (pubkey, mut sk) = generate_keypair_from_seed(*child_seed);
        sk.zeroize();
        validate_public_key_curve(&pubkey)
            .map_err(|e| ScrupleError::Crypto(format!("invalid ephemeral backup pubkey: {e}")))?;

        let mut id_bytes = [0u8; 8];
        getrandom::getrandom(&mut id_bytes)
            .map_err(|e| ScrupleError::Crypto(format!("CSPRNG failure: {e}")))?;
        let verify_word_indices = pick_three_distinct_word_indices()?;

        Ok(Self {
            id: hex::encode(id_bytes),
            mnemonic: phrase,
            pubkey,
            verify_word_indices,
        })
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn mnemonic_phrase(&self) -> &str {
        self.mnemonic.as_str()
    }

    pub fn pubkey(&self) -> [u8; PK_LEN] {
        self.pubkey
    }

    pub fn verify_word_indices(&self) -> [usize; 3] {
        self.verify_word_indices
    }

    /// Derive `count` multisig HD public keys (`start_index..start_index + count`) strictly in
    /// volatile RAM, immediately zeroizing the master seed and every temporary secret key.
    pub fn derive_pubkey_pool(
        &self,
        account: u32,
        start_index: u32,
        count: usize,
    ) -> ScrupleResult<Vec<[u8; PK_LEN]>> {
        let mnemonic = parse_mnemonic_24(self.mnemonic.as_str())
            .map_err(|e| ScrupleError::Crypto(format!("invalid ephemeral mnemonic: {e}")))?;
        let seed = mnemonic_to_master_seed(&mnemonic, "");
        let mut pool = Vec::with_capacity(count);
        for offset in 0..count {
            let idx = start_index.checked_add(offset as u32).ok_or_else(|| {
                ScrupleError::InvalidArgument("multisig keypool index overflow".into())
            })?;
            let pk = derive_multisig_pubkey(&seed, account, idx);
            validate_public_key_curve(&pk).map_err(|e| {
                ScrupleError::Crypto(format!("invalid ephemeral backup pool pubkey: {e}"))
            })?;
            pool.push(pk);
        }
        Ok(pool)
    }
}

fn pick_three_distinct_word_indices() -> ScrupleResult<[usize; 3]> {
    let mut picked = [0usize; 3];
    let mut count = 0usize;
    let mut buf = [0u8; 16];
    while count < 3 {
        getrandom::getrandom(&mut buf)
            .map_err(|e| ScrupleError::Crypto(format!("CSPRNG failure: {e}")))?;
        for &b in &buf {
            if b >= 240 {
                continue; // rejection sampling for uniform 1..=24
            }
            let idx = usize::from(b % 24) + 1;
            if !picked[..count].contains(&idx) {
                picked[count] = idx;
                count += 1;
                if count == 3 {
                    break;
                }
            }
        }
    }
    picked.sort_unstable();
    Ok(picked)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::onchain::hd::derive_multisig_keypair;

    #[test]
    fn pairing_response_pop_m9_l4_verification_and_no_downgrade() {
        let (init_pk, _) = generate_keypair_from_seed([0x11; 32]);
        let (cos_pk, cos_sk) = generate_keypair_from_seed([0x22; 32]);
        let (extra1, _) = generate_keypair_from_seed([0x23; 32]);
        let session = [1, 2, 3, 4, 5, 6, 7, 8];

        let resp = create_signed_pairing_response(
            Network::Mainnet,
            session,
            &init_pk,
            ProtoCosignerRole::Phone,
            "Phone A".into(),
            cos_pk,
            &cos_sk,
            vec![extra1],
        )
        .unwrap();
        let qr = resp.encode().unwrap();
        let decoded = match MultisigQrMessage::decode(&qr).unwrap() {
            MultisigQrMessage::Response(r) => r,
            other => panic!("expected Response, got {other:?}"),
        };
        assert_eq!(
            verify_pairing_response_compat(&decoded, Network::Mainnet, &session, &init_pk).unwrap(),
            PopMetadataAuth::Authenticated
        );

        // Tampering label on a v3 PoP MUST NOT downgrade to legacy v1/v2!
        let mut tampered_label = decoded.clone();
        tampered_label.cosigner_label = "Evil Label".into();
        assert!(
            verify_pairing_response_compat(&tampered_label, Network::Mainnet, &session, &init_pk)
                .is_err()
        );

        // Self-pairing (cosigner == initiator) rejected before crypto.
        assert!(
            verify_pairing_response_compat(&decoded, Network::Mainnet, &session, &cos_pk).is_err()
        );

        // Bad PoP with invalid extra pubkey MUST fail with PoP error before curve-checking extras.
        let mut bad_pop_bad_extra = decoded.clone();
        bad_pop_bad_extra.pop_sig[0] ^= 0xff;
        bad_pop_bad_extra.extra_pubkeys.push([0u8; PK_LEN]);
        let err = verify_pairing_response_compat(
            &bad_pop_bad_extra,
            Network::Mainnet,
            &session,
            &init_pk,
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("proof-of-possession"),
            "expected PoP failure before extra curve check, got: {err}"
        );
    }

    /// `W1-P1-15`: strict version dispatch (`v3 -> scruple-ms-pop-v3`, `v2 -> scruple-ms-pop-v2`
    /// even when `pool_size == 1`, `v1 -> scruple-ms-pop-v1`) with zero cross-version downgrade.
    #[test]
    fn pairing_response_strict_version_dispatch_v1_v2_pool1_v3_zero_downgrade() {
        let (init_pk, _) = generate_keypair_from_seed([0x31; 32]);
        let (cos_pk, cos_sk) = generate_keypair_from_seed([0x32; 32]);
        let session = [9, 8, 7, 6, 5, 4, 3, 2];

        // 1. Legitimate v2 response with `pool_size == 1` (`extra_pubkeys` empty) uses `v2` domain.
        let v2_digest = response_pop_digest_v2(
            ProtoNetwork::Mainnet,
            &session,
            &init_pk,
            &cos_pk,
            &[],
        );
        let v2_sig = sign_message_checked(&cos_pk, &cos_sk, &v2_digest).unwrap();
        let v2_pool1 = PairingResponse {
            version: XSLMS_VERSION_POOL,
            network: ProtoNetwork::Mainnet,
            session_id: session,
            cosigner_role: ProtoCosignerRole::Phone,
            cosigner_label: "LegacyV2".into(),
            cosigner_pubkey: cos_pk,
            pop_sig: v2_sig,
            extra_pubkeys: Vec::new(),
        };
        let v2_qr = v2_pool1.encode().unwrap();
        let v2_decoded = match MultisigQrMessage::decode(&v2_qr).unwrap() {
            MultisigQrMessage::Response(r) => r,
            other => panic!("expected Response, got {other:?}"),
        };
        assert_eq!(v2_decoded.version, XSLMS_VERSION_POOL);
        assert_eq!(
            verify_pairing_response_compat(&v2_decoded, Network::Mainnet, &session, &init_pk)
                .unwrap(),
            PopMetadataAuth::UnauthenticatedLegacy
        );

        // 2. Legitimate v1 response uses `v1` domain.
        let v1_digest = response_pop_digest(ProtoNetwork::Mainnet, &session, &init_pk, &cos_pk);
        let v1_sig = sign_message_checked(&cos_pk, &cos_sk, &v1_digest).unwrap();
        let v1_resp = PairingResponse {
            version: XSLMS_VERSION,
            network: ProtoNetwork::Mainnet,
            session_id: session,
            cosigner_role: ProtoCosignerRole::Phone,
            cosigner_label: "LegacyV1".into(),
            cosigner_pubkey: cos_pk,
            pop_sig: v1_sig,
            extra_pubkeys: Vec::new(),
        };
        let v1_qr = v1_resp.encode().unwrap();
        let v1_decoded = match MultisigQrMessage::decode(&v1_qr).unwrap() {
            MultisigQrMessage::Response(r) => r,
            other => panic!("expected Response, got {other:?}"),
        };
        assert_eq!(v1_decoded.version, XSLMS_VERSION);
        assert_eq!(
            verify_pairing_response_compat(&v1_decoded, Network::Mainnet, &session, &init_pk)
                .unwrap(),
            PopMetadataAuth::UnauthenticatedLegacy
        );

        // 3. Zero downgrade: v3 header carrying a v2 or v1 signature MUST fail.
        let mut v3_with_v2_sig = v2_decoded.clone();
        v3_with_v2_sig.version = XSLMS_VERSION_POP_V3;
        assert!(
            verify_pairing_response_compat(&v3_with_v2_sig, Network::Mainnet, &session, &init_pk)
                .is_err()
        );
        let mut v3_with_v1_sig = v1_decoded.clone();
        v3_with_v1_sig.version = XSLMS_VERSION_POP_V3;
        assert!(
            verify_pairing_response_compat(&v3_with_v1_sig, Network::Mainnet, &session, &init_pk)
                .is_err()
        );

        // 4. Zero downgrade: v2 header carrying a v1 signature MUST fail.
        let mut v2_with_v1_sig = v1_decoded;
        v2_with_v1_sig.version = XSLMS_VERSION_POOL;
        assert!(
            verify_pairing_response_compat(&v2_with_v1_sig, Network::Mainnet, &session, &init_pk)
                .is_err()
        );
    }

    #[test]
    fn key_share_sign_verify_and_ephemeral_backup_debug_redacted() {
        let (pk, sk) = generate_keypair_from_seed([0x44; 32]);
        let ks = create_signed_key_share(
            Network::Mainnet,
            ProtoCosignerRole::Desktop,
            "Desktop".into(),
            pk,
            &sk,
        )
        .unwrap();
        let qr = ks.encode().unwrap();
        let decoded = match MultisigQrMessage::decode(&qr).unwrap() {
            MultisigQrMessage::KeyShare(k) => k,
            other => panic!("expected KeyShare, got {other:?}"),
        };
        assert_eq!(
            verify_key_share_compat(&decoded, Network::Mainnet).unwrap(),
            PopMetadataAuth::Authenticated
        );
        // Network mismatch fails.
        assert!(verify_key_share_compat(&decoded, Network::Testnet).is_err());

        // EphemeralBackupKey redacts mnemonic in Debug and produces 3 distinct sorted indices 1..=24.
        let eph = EphemeralBackupKey::generate_random().unwrap();
        let dbg = format!("{eph:?}");
        assert_eq!(
            dbg,
            format!(
                "EphemeralBackupKey {{ id: {:?}, mnemonic: \"<redacted>\", pubkey_prefix: {:?} }}",
                eph.id(),
                hex::encode(&eph.pubkey()[..6]),
            ),
            "Debug output must contain only id, literal <redacted>, and pubkey_prefix"
        );
        let idxs = eph.verify_word_indices();
        assert!(idxs[0] >= 1 && idxs[0] < idxs[1] && idxs[1] < idxs[2] && idxs[2] <= 24);
        let pool = eph.derive_pubkey_pool(0, 0, 2).unwrap();
        assert_eq!(pool.len(), 2);
        assert_eq!(pool[0], eph.pubkey());
    }

    #[test]
    fn final_vault_and_cosign_request_qr_roundtrip() {
        let seed_a = [0x11u8; 64];
        let seed_b = [0x22u8; 64];
        let (pk_a0, _sk_a0) = derive_multisig_keypair(&seed_a, 0, 0);
        let (pk_a1, _) = derive_multisig_keypair(&seed_a, 0, 1);
        let (pk_b0, _sk_b0) = derive_multisig_keypair(&seed_b, 0, 0);
        let (pk_b1, _) = derive_multisig_keypair(&seed_b, 0, 1);

        let vault = MultisigVault::new_with_pools(
            "2-of-2 Test".into(),
            2,
            0,
            vec![
                ("Device A".into(), CosignerRole::Desktop, vec![pk_a0, pk_a1], None),
                ("Device B".into(), CosignerRole::Phone, vec![pk_b0, pk_b1], None),
            ],
            1_700_000_000,
        )
        .unwrap();
        let payload = final_payload_from_multisig_vault(&vault, Network::Mainnet, [9; 8], true)
            .unwrap();
        let qr = payload.encode().unwrap();
        let decoded = match MultisigQrMessage::decode(&qr).unwrap() {
            MultisigQrMessage::FinalVault(v) => v,
            other => panic!("expected FinalVault, got {other:?}"),
        };
        let imported =
            multisig_vault_from_final_payload(&decoded, Network::Mainnet, 1_700_000_001).unwrap();
        assert_eq!(imported.id, vault.id);
        assert_eq!(imported.security_code(Network::Mainnet).unwrap(), vault.security_code(Network::Mainnet).unwrap());
        assert_eq!(imported.pool_size(), 2);
    }
}
