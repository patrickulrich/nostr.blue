//! Pure-Rust Bitcoin Cash (`BCH`) wallet DTOs, error types, fee estimator,
//! BIP-44 first-receive-address derivation, and Web Worker RPC protocol shared
//! between `nostrblue-bch`, `nostrblue-bch-wasm`, `nostrblue-wallets-ui`, and
//! the root app without linking `nostrblue-bch` or `bitcoin` into main Web WASM.

use std::collections::BTreeMap;

use bitcoin_hashes::hash160;
use secp256k1::{PublicKey as SecpPublicKey, Secp256k1};
use serde::{Deserialize, Serialize};

use crate::nips::bch_tips::{encode_cashaddr_p2pkh, CashAddrNetwork};
use crate::wallet_keys::derive_bip32_secp_privkey;

/// Standard BIP-44 lookahead gap limit for HD address discovery and full rescan.
pub const HD_GAP_LIMIT: u32 = 20;

/// Default minimum relay fee rate on Bitcoin Cash (`1 sat/byte`).
pub const DEFAULT_MIN_FEE_PER_BYTE: u64 = 1;

/// Hard safety ceiling on fee rate (`50 sat/byte`) to prevent fee calculation bugs.
pub const MAX_SAFE_FEE_PER_BYTE: u64 = 50;

/// Mainnet coinbase maturity depth (`100` blocks).
pub const MAINNET_COINBASE_MATURITY: u64 = 100;

/// Threshold of spendable UTXOs above which the UI suggests 1-click UTXO consolidation.
pub const UTXO_CONSOLIDATION_HINT_THRESHOLD: usize = 25;

/// Maximum inputs batched into a single UTXO consolidation transaction.
pub const MAX_CONSOLIDATION_INPUTS: usize = 100;

/// Conservative P2PKH input byte size (compressed pubkey, worst-case 72-byte DER sig + 0x41).
pub const P2PKH_COMPRESSED_INPUT_BYTES: usize = 149;

/// Conservative P2PKH input byte size (uncompressed 65-byte pubkey for legacy WIF sweeps).
pub const P2PKH_UNCOMPRESSED_INPUT_BYTES: usize = 181;

/// P2PKH output byte size (`8 value + 1 len + 25 script`).
pub const P2PKH_OUTPUT_BYTES: usize = 34;

/// Curated public Bitcoin Cash mainnet Fulcrum WSS server pool (port 50004).
pub const CURATED_FULCRUM_MAINNET_SERVERS: &[&str] = &[
    "wss://bch.imaginary.cash:50004",
    "wss://blackie.c3-soft.com:50004",
    "wss://bch.cyberbits.eu:50004",
    "wss://cashnode.bch.ninja:50004",
    "wss://fulcrum.greyh.at:50004",
    "wss://bch.loping.net:50004",
];

pub type BchResult<T> = Result<T, BchError>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BchError {
    Transport(String),
    BroadcastRejected {
        code: Option<i64>,
        message: String,
    },
    BroadcastAmbiguous(String),
    InsufficientFunds {
        available: u64,
        required: u64,
    },
    DustOutput {
        amount: u64,
        dust_floor: u64,
    },
    FeeCeilingExceeded {
        fee: u64,
        max_fee: u64,
        tx_bytes: usize,
    },
    InvalidAddress(String),
    CashTokensProtected(String),
    Crypto(String),
    Storage(String),
    Electrum {
        method: String,
        code: Option<i64>,
        message: String,
    },
    CheckpointMismatch(String),
    InvalidTx(String),
    InvalidArgument(String),
}

impl std::fmt::Display for BchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Transport(s) => write!(f, "network transport error: {s}"),
            Self::BroadcastRejected { code, message } => {
                write!(f, "broadcast rejected by Fulcrum (code {code:?}): {message}")
            }
            Self::BroadcastAmbiguous(s) => write!(
                f,
                "broadcast outcome ambiguous (transaction may already be in mempool): {s}"
            ),
            Self::InsufficientFunds {
                available,
                required,
            } => write!(
                f,
                "insufficient spendable BCH: available {available} sats, required {required} sats"
            ),
            Self::DustOutput { amount, dust_floor } => write!(
                f,
                "output amount {amount} sats is below BCH dust floor ({dust_floor} sats)"
            ),
            Self::FeeCeilingExceeded {
                fee,
                max_fee,
                tx_bytes,
            } => write!(
                f,
                "computed fee {fee} sats exceeds safe ceiling ({max_fee} sats for {tx_bytes} bytes)"
            ),
            Self::InvalidAddress(s) => write!(f, "invalid Bitcoin Cash address: {s}"),
            Self::CashTokensProtected(s) => write!(
                f,
                "CashTokens UTXO quarantined and cannot be spent by plain BCH flows: {s}"
            ),
            Self::Crypto(s) => write!(f, "cryptographic error: {s}"),
            Self::Storage(s) => write!(f, "encrypted storage error: {s}"),
            Self::Electrum {
                method,
                code: _,
                message,
            } => write!(f, "Fulcrum RPC error ({method}): {message}"),
            Self::CheckpointMismatch(s) => {
                write!(f, "Fulcrum server failed BCH block 792,772 checkpoint: {s}")
            }
            Self::InvalidTx(s) => write!(f, "invalid transaction or proof: {s}"),
            Self::InvalidArgument(s) => write!(f, "invalid argument: {s}"),
        }
    }
}

impl std::error::Error for BchError {}

impl BchError {
    /// Returns `true` iff this error represents a definite pre-mempool rejection where the
    /// transaction was NOT accepted and a 1x UTXO refresh-and-retry is safe.
    pub fn is_retryable_mempool_conflict(&self) -> bool {
        match self {
            Self::BroadcastRejected { code, message } => {
                is_retryable_conflict_message(*code, message)
            }
            Self::Electrum {
                method,
                code,
                message,
            } if method == "blockchain.transaction.broadcast" => {
                is_retryable_conflict_message(*code, message)
            }
            _ => false,
        }
    }
}

/// Classify a Fulcrum broadcast error message into definite pre-mempool UTXO conflict vs
/// already-accepted / non-retryable rejection.
pub fn is_retryable_conflict_message(code: Option<i64>, msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    if lower.contains("already in block chain")
        || lower.contains("txn-already-in-mempool")
        || lower.contains("txn-already-known")
    {
        return false;
    }
    lower.contains("txn-mempool-conflict")
        || lower.contains("missing inputs")
        || lower.contains("bad-txns-inputs-missingorspent")
        || lower.contains("bad-txns-inputs-spent")
        || code == Some(18)
        || lower.contains("code 18")
        || lower.contains("code: 18")
}

/// Bitcoin Cash network selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BchNetwork {
    #[default]
    Mainnet,
    Chipnet,
}

impl BchNetwork {
    pub const fn cashaddr_network(self) -> CashAddrNetwork {
        match self {
            Self::Mainnet => CashAddrNetwork::Mainnet,
            Self::Chipnet => CashAddrNetwork::Testnet,
        }
    }
}

/// Derivation scheme selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BchDerivationScheme {
    /// Standard SLIP-44 Bitcoin Cash path: `m/44'/145'/0'/{0|1}/{index}`.
    #[default]
    StandardBip44Coin145,
    /// Legacy pre-SLIP-44 coin-0 path (external seed sweep only): `m/44'/0'/0'/{0|1}/{index}`.
    LegacyBtcCoin0,
}

impl BchDerivationScheme {
    pub const fn coin_type(self) -> u32 {
        match self {
            Self::StandardBip44Coin145 => 145,
            Self::LegacyBtcCoin0 => 0,
        }
    }
}

/// BIP-44 chain branch: external receive (`0`) or internal change (`1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BchChain {
    External = 0,
    Change = 1,
}

impl BchChain {
    pub const fn as_u32(self) -> u32 {
        match self {
            Self::External => 0,
            Self::Change => 1,
        }
    }
}

/// Public derived BCH address metadata (zero secret key material).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DerivedBchAddress {
    pub chain: BchChain,
    pub index: u32,
    pub cashaddr: String,
    pub script_pubkey_hex: String,
    pub scripthash: String,
    pub pubkey_hash_hex: String,
}

/// Derive the first external receive CashAddr (`m/44'/145'/0'/0/0`) directly from a
/// BIP-39 Funding Key mnemonic without pulling in `nostrblue-bch` or `bitcoin`.
pub fn derive_first_receive_address(
    mnemonic_phrase: &str,
    network: BchNetwork,
) -> BchResult<String> {
    const HARDENED: u32 = 1 << 31;
    let path = [44 | HARDENED, 145 | HARDENED, HARDENED, 0, 0];
    let sk = derive_bip32_secp_privkey(mnemonic_phrase, None, &path).map_err(BchError::Crypto)?;
    let secp = Secp256k1::signing_only();
    let pk = SecpPublicKey::from_secret_key(&secp, &sk);
    let pkh_bytes = hash160::Hash::hash(&pk.serialize()).to_byte_array();
    Ok(encode_cashaddr_p2pkh(network.cashaddr_network(), &pkh_bytes))
}

/// Canonical outpoint string key `"<txid>:<vout>"`.
pub fn outpoint_key(txid: &str, vout: u32) -> String {
    format!("{}:{vout}", txid.trim().to_ascii_lowercase())
}

/// One UTXO tracked by the BCH wallet engine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpendableUtxo {
    pub txid: String,
    pub vout: u32,
    pub value_sats: u64,
    /// Block height (`0` for unconfirmed mempool UTXOs).
    pub height: u64,
    #[serde(default)]
    pub is_coinbase: bool,
    /// Defense-in-depth CashTokens quarantine flag (`token_data` OR raw script prefix `0xef`).
    #[serde(default)]
    pub has_cashtokens: bool,
    pub chain: BchChain,
    pub hd_index: u32,
    pub cashaddr: String,
    pub script_pubkey_hex: String,
    pub scripthash: String,
    /// True when materialized locally as synthetic 0-conf HD change before Fulcrum indexes it.
    #[serde(default)]
    pub synthetic_local: bool,
}

impl SpendableUtxo {
    pub fn outpoint_key(&self) -> String {
        outpoint_key(&self.txid, self.vout)
    }

    pub fn is_confirmed(&self) -> bool {
        self.height > 0
    }

    pub fn is_mature(&self, chain_tip: u64) -> bool {
        if !self.is_coinbase {
            return true;
        }
        self.height > 0
            && chain_tip.saturating_sub(self.height).saturating_add(1) >= MAINNET_COINBASE_MATURITY
    }
}

/// Compute exact conservative serialized transaction size in bytes.
pub fn estimate_tx_bytes(
    input_count: usize,
    uncompressed_inputs: bool,
    output_script_lens: &[usize],
    has_p2pkh_change: bool,
) -> usize {
    let out_count = output_script_lens.len() + usize::from(has_p2pkh_change);
    let overhead = 4 + compact_size_len(input_count) + compact_size_len(out_count) + 4;
    let per_input = if uncompressed_inputs {
        P2PKH_UNCOMPRESSED_INPUT_BYTES
    } else {
        P2PKH_COMPRESSED_INPUT_BYTES
    };
    let inputs_bytes = input_count.saturating_mul(per_input);
    let mut outputs_bytes = 0usize;
    for &slen in output_script_lens {
        outputs_bytes = outputs_bytes.saturating_add(8 + compact_size_len(slen) + slen);
    }
    if has_p2pkh_change {
        outputs_bytes = outputs_bytes.saturating_add(P2PKH_OUTPUT_BYTES);
    }
    overhead + inputs_bytes + outputs_bytes
}

fn compact_size_len(n: usize) -> usize {
    match n {
        0..=0xfc => 1,
        0xfd..=0xffff => 3,
        0x1_0000..=0xffff_ffff => 5,
        _ => 9,
    }
}

/// Double-Spend Proof returned by `blockchain.transaction.dsproof.get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BchDsProof {
    pub dspid: String,
    pub txid: String,
    pub outpoint_txid: Option<String>,
    pub outpoint_vout: Option<u32>,
    #[serde(default)]
    pub descendants: Vec<String>,
}

/// Aggregated Bitcoin Cash wallet balance summary in satoshis (`1 BCH = 100,000,000 sats`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BchBalanceSummary {
    pub confirmed_spendable_sats: u64,
    pub unconfirmed_spendable_sats: u64,
    pub spendable_sats: u64,
    pub frozen_sats: u64,
    pub cashtokens_quarantined_sats: u64,
    pub cashtokens_utxo_count: usize,
    pub pending_outgoing_sats: u64,
    pub total_sats: u64,
    pub utxo_count: usize,
    pub needs_consolidation_hint: bool,
}

/// Fee estimation preview for a BCH send or send-max transaction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BchFeeEstimate {
    pub fee_sats: u64,
    pub fee_rate_per_byte: u64,
    pub estimated_bytes: usize,
    pub input_count: usize,
    pub change_sats: u64,
    pub sendable_amount_sats: u64,
}

/// Result of broadcasting a BCH transaction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BchSendResult {
    pub txid: String,
    pub recipient_vout: u32,
    pub amount_sats: u64,
    pub fee_sats: u64,
    pub change_sats: u64,
    pub change_vout: Option<u32>,
    pub raw_tx_hex: String,
    pub size_bytes: usize,
}

/// Deduplicated wallet transaction history entry (newest-first).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BchHistoryEntry {
    pub txid: String,
    pub height: Option<u64>,
    pub timestamp: Option<u64>,
    pub net_delta_sats: i64,
    pub fee_sats: Option<u64>,
    pub confirmed: bool,
    /// Strictly local encrypted memo (NEVER broadcast on Nostr).
    pub memo: Option<String>,
}

/// Broadcast lifecycle status for write-ahead tracked outgoing BCH transactions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum PendingTxStatus {
    BroadcastPending,
    #[default]
    BroadcastAccepted,
    Ambiguous,
}

/// One recipient output for multi-output BCH transactions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BchOutputRecipient {
    pub cashaddr: String,
    pub amount_sats: u64,
}

/// Locally broadcast unconfirmed outgoing transaction tracked until Fulcrum indexes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingBroadcastBchTx {
    pub txid: String,
    pub amount_sats: u64,
    pub fee_sats: u64,
    pub recipient_address: String,
    pub recipient_vout: u32,
    pub spent_outpoints: Vec<String>,
    pub synthetic_change: Option<SpendableUtxo>,
    pub created_at_secs: u64,
    #[serde(default)]
    pub local_memo: Option<String>,
    #[serde(default)]
    pub missing_sync_count: u32,
    #[serde(default)]
    pub status: PendingTxStatus,
    #[serde(default)]
    pub raw_tx_hex: Option<String>,
}

/// Broadcast BCH tip whose Nostr receipt event failed to publish (retryable without re-spending).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StrandedTipReceipt {
    pub txid: String,
    pub vout: u32,
    pub amount_sats: u64,
    pub recipient_pubkey: String,
    pub recipient_address: String,
    pub target_event_id: Option<String>,
    pub target_coordinate: Option<String>,
    pub target_kind: Option<u16>,
    pub comment: String,
    pub created_at_secs: u64,
    #[serde(default)]
    pub anonymous: bool,
    #[serde(default)]
    pub is_superchat: bool,
    #[serde(default)]
    pub target_relay_hint: Option<String>,
}

/// Result of verifying an on-chain BCH payment via Fulcrum raw-tx + DSProof + optional SPV Merkle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BchPaymentVerification {
    pub txid: String,
    pub matched_vout: u32,
    pub paid_sats: u64,
    pub confirmations: u32,
    pub confirmed: bool,
    pub block_height: Option<u64>,
    #[serde(default)]
    pub block_time: Option<u64>,
    pub double_spend_detected: bool,
    pub spv_merkle_verified: bool,
    pub op_return_data: Option<Vec<u8>>,
}

/// Projected reactive snapshot sent from `BchWalletEngine` (native or Worker) to UI signals.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BchProjectedSnapshot {
    pub balance: BchBalanceSummary,
    pub server_url: String,
    pub chain_tip: u64,
    pub fee_rate_sat_per_byte: u64,
    pub last_sync_secs: u64,
    pub current_receive_address: Option<String>,
    pub published_tip_address: Option<String>,
    pub all_external_addresses: Vec<String>,
    pub xpub: Option<String>,
    pub utxos: Vec<SpendableUtxo>,
    pub frozen_outpoints: Vec<String>,
    pub pending_spent_outpoints: Vec<String>,
    pub utxo_labels: BTreeMap<String, String>,
    pub history: Vec<BchHistoryEntry>,
    pub pending_outgoing: Vec<PendingBroadcastBchTx>,
    pub dsproofs: Vec<BchDsProof>,
    pub stranded_receipts: Vec<StrandedTipReceipt>,
}

/// Push notifications emitted from `/bch-worker.js` to the main thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum BchWorkerPushEvent {
    NewTipHeight { height: u64 },
    ScripthashChanged { scripthash: String },
    DsProofAlert,
    Disconnected,
    TransportState { mode: String, server_url: Option<String> },
}

/// RPC requests handled by `crates/bch-wasm` inside `/bch-worker.js`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum BchWorkerRequest {
    Init {
        owner_pubkey: String,
        seed_fingerprint: String,
        mnemonic: String,
        storage_key: String,
        legacy_storage_key: String,
    },
    Sync {
        custom_server: Option<String>,
    },
    FullRescan {
        custom_server: Option<String>,
    },
    AllocateReceiveAddress,
    RotatePublishedTipAddress,
    SetUtxoFrozen {
        outpoint: String,
        frozen: bool,
    },
    SetUtxoLabel {
        outpoint: String,
        label: Option<String>,
    },
    SetTxMemo {
        txid: String,
        memo: Option<String>,
    },
    DisconnectFulcrum,
    EstimateSendFee {
        recipient_cashaddr: String,
        amount_sats: u64,
        op_return_data: Option<Vec<u8>>,
        fee_rate_override: Option<u64>,
    },
    EstimateSendMaxFee {
        recipient_cashaddr: String,
        fee_rate_override: Option<u64>,
    },
    Send {
        custom_server: Option<String>,
        recipient_cashaddr: String,
        amount_sats: u64,
        op_return_data: Option<Vec<u8>>,
        local_memo: Option<String>,
        fee_rate_override: Option<u64>,
    },
    SendMany {
        custom_server: Option<String>,
        recipients: Vec<BchOutputRecipient>,
        op_return_data: Option<Vec<u8>>,
        local_memo: Option<String>,
        fee_rate_override: Option<u64>,
    },
    RebroadcastPendingTx {
        custom_server: Option<String>,
        txid: String,
    },
    ReleaseAmbiguousTx {
        custom_server: Option<String>,
        txid: String,
    },
    SendMax {
        custom_server: Option<String>,
        recipient_cashaddr: String,
        local_memo: Option<String>,
        fee_rate_override: Option<u64>,
    },
    ConsolidateUtxos {
        custom_server: Option<String>,
    },
    SweepWif {
        custom_server: Option<String>,
        wif: String,
    },
    SweepExternalMnemonic {
        custom_server: Option<String>,
        external_mnemonic: String,
        scheme: BchDerivationScheme,
    },
    RecordStrandedReceipt {
        receipt: StrandedTipReceipt,
    },
    ClearStrandedReceipt {
        txid: String,
    },
    VerifyPayment {
        custom_server: Option<String>,
        txid: String,
        expected_addresses: Vec<String>,
        min_sats: u64,
        require_spv_if_confirmed: bool,
    },
    PurgeAccountBlobs {
        base_prefix: String,
    },
    Shutdown,
}

/// RPC responses returned by `crates/bch-wasm`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BchWorkerResponse {
    Ok,
    Snapshot {
        snapshot: BchProjectedSnapshot,
    },
    AddressWithSnapshot {
        cashaddr: String,
        snapshot: BchProjectedSnapshot,
    },
    FeeEstimate {
        estimate: BchFeeEstimate,
    },
    SendResult {
        result: Result<BchSendResult, BchError>,
        snapshot: Option<BchProjectedSnapshot>,
    },
    StringWithSnapshot {
        value: String,
        snapshot: BchProjectedSnapshot,
    },
    BoolWithSnapshot {
        value: bool,
        snapshot: BchProjectedSnapshot,
    },
    Verification {
        verification: BchPaymentVerification,
    },
}
