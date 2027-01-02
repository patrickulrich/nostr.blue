//! 1-Click Scruple L1 On-Chain ↔ SIP-0002 eCash Bridge helpers.

use scruple_cash_core::{Hash32, MeltSpeed};
use serde::{Deserialize, Serialize};

use crate::ecash::engine::{MeltSubmission, ScrupleEcashEngine};
use crate::error::ScrupleResult;
use crate::onchain::state::{OnChainSendResult, ScrupleOnChainEngine};
use crate::traits::{ScrupleClock, ScrupleStorage, ScrupleTransport, StarkProverBackend};

/// Result of initiating a 1-click L1 On-Chain -> SIP-0002 eCash deposit.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BridgeDepositResult {
    pub fed_id_hex: String,
    pub quote_id: String,
    pub vault_address: String,
    pub l1_send: OnChainSendResult,
}

/// Result of initiating a 1-click SIP-0002 eCash -> L1 On-Chain withdrawal.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BridgeWithdrawResult {
    pub fed_id_hex: String,
    pub receive_address: String,
    pub receive_hd_index: u32,
    pub melt: MeltSubmission,
}

/// 1-click L1 → eCash deposit:
/// 1. Requests a verified SQIsign owner-bound mint quote from `fed_id` (verifying `>= M` ML-DSA-65 guardian sigs).
/// 2. Builds, signs, and broadcasts an L1 transaction from the on-chain wallet to the federation's v2 multisig vault address.
/// 3. Caller's pending monitor polls `/v1/mint/quote/xsl/{quote_id}` and automatically claims once confirmed.
pub async fn deposit_l1_to_ecash<T, S, P, C>(
    onchain: &mut ScrupleOnChainEngine<T, S, C>,
    ecash: &mut ScrupleEcashEngine<T, S, P, C>,
    fed_id: &Hash32,
    amount_grains: u64,
    fee_rate_override: Option<u64>,
) -> ScrupleResult<BridgeDepositResult>
where
    T: ScrupleTransport,
    S: ScrupleStorage,
    P: StarkProverBackend,
    C: ScrupleClock,
{
    // Dry-run L1 coin selection BEFORE requesting a mint quote so insufficient/frozen L1 funds
    // never leave an orphaned unpaid PendingMintQuote on the wallet (`P1-4`).
    onchain.dry_run_select_send(amount_grains, fee_rate_override)?;

    let quote = ecash.request_mint_quote(fed_id, amount_grains).await?;
    let l1_send = onchain
        .send(&quote.address, amount_grains, fee_rate_override)
        .await?;
    Ok(BridgeDepositResult {
        fed_id_hex: hex::encode(fed_id),
        quote_id: quote.quote_id,
        vault_address: quote.address,
        l1_send,
    })
}

/// 1-click eCash → L1 withdrawal:
/// 1. Allocates a fresh even HD receive address from the L1 on-chain wallet.
/// 2. Requests a melt quote and executes a STARK-proven `POST /v1/melt/xsl` to that address,
///    rolling back `next_receive_index` cleanly if `melt_to_l1` fails before submission (`P1-4`).
pub async fn withdraw_ecash_to_l1<T, S, P, C>(
    onchain: &mut ScrupleOnChainEngine<T, S, C>,
    ecash: &mut ScrupleEcashEngine<T, S, P, C>,
    fed_id: &Hash32,
    amount_grains: u64,
    speed: MeltSpeed,
) -> ScrupleResult<BridgeWithdrawResult>
where
    T: ScrupleTransport,
    S: ScrupleStorage,
    P: StarkProverBackend,
    C: ScrupleClock,
{
    let receive = onchain.allocate_receive_address().await?;
    let melt = match ecash
        .melt_to_l1(fed_id, &receive.address, amount_grains, speed)
        .await
    {
        Ok(m) => m,
        Err(err) => {
            // Only roll back if the melt did not leave an ambiguous in-flight state
            // or a persisted WAL PendingMeltRecord referencing this reserved L1 address.
            let has_pending_for_addr = ecash
                .state()
                .pending_melts
                .values()
                .any(|m| m.target_address == receive.address);
            if !matches!(err, crate::ScrupleError::OutcomeAmbiguous { .. }) && !has_pending_for_addr
            {
                let _ = onchain.rollback_unspent_receive_index(receive.index).await;
            }
            return Err(err);
        }
    };
    Ok(BridgeWithdrawResult {
        fed_id_hex: hex::encode(fed_id),
        receive_address: receive.address,
        receive_hd_index: receive.index,
        melt,
    })
}
