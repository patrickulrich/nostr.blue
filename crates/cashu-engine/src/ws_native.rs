//! Native (Desktop & FOSS Android) NUT-17 subscription bridge backed by CDK
//! `Wallet::subscribe` / `ActiveSubscription` (with bundled TLS roots and
//! proxy/Tor routing).

use std::sync::Arc;

use cdk::nuts::{MeltQuoteState, MintQuoteState, NotificationPayload, State};
use cdk::wallet::{WalletRepository, WalletSubscription};
use nostrblue_protocol::cashu_types::{
    CashuMeltQuoteState, CashuMintQuoteState, CashuProofState, CashuProofStateEntry,
};
use tokio::sync::{mpsc, oneshot};

#[derive(Debug, Clone)]
pub enum NativeQuoteNotification {
    Mint(CashuMintQuoteState),
    Melt(CashuMeltQuoteState),
}

fn map_mint_state(s: MintQuoteState) -> CashuMintQuoteState {
    match s {
        MintQuoteState::Unpaid => CashuMintQuoteState::Unpaid,
        MintQuoteState::Paid => CashuMintQuoteState::Paid,
        MintQuoteState::Issued => CashuMintQuoteState::Issued,
    }
}

fn map_melt_state(s: MeltQuoteState) -> CashuMeltQuoteState {
    match s {
        MeltQuoteState::Unpaid => CashuMeltQuoteState::Unpaid,
        MeltQuoteState::Pending => CashuMeltQuoteState::Pending,
        MeltQuoteState::Paid => CashuMeltQuoteState::Paid,
        MeltQuoteState::Failed => CashuMeltQuoteState::Failed,
        MeltQuoteState::Unknown => CashuMeltQuoteState::Unknown,
    }
}

fn map_proof_state(s: State) -> CashuProofState {
    match s {
        State::Unspent => CashuProofState::Unspent,
        State::Pending => CashuProofState::Pending,
        State::Reserved => CashuProofState::Reserved,
        State::PendingSpent => CashuProofState::PendingSpent,
        State::Spent => CashuProofState::Spent,
    }
}

async fn find_wallet_for_mint(
    repo: &WalletRepository,
    mint_parsed: &cdk::mint_url::MintUrl,
    mint_url: &str,
) -> Result<cdk::wallet::Wallet, String> {
    if let Ok(w) = repo.get_wallet(mint_parsed, &cdk::nuts::CurrencyUnit::Sat).await {
        return Ok(w);
    }
    repo.get_wallets()
        .await
        .into_iter()
        .find(|w| w.mint_url == *mint_parsed)
        .ok_or_else(|| format!("Mint not found {mint_url}"))
}

/// Subscribe to a BOLT11 mint or melt quote via CDK's native WebSocket / HTTP fallback.
pub async fn subscribe_quote_native(
    repo: Arc<WalletRepository>,
    mint_url: &str,
    quote_id: String,
    is_mint_quote: bool,
) -> Result<(mpsc::Receiver<NativeQuoteNotification>, oneshot::Sender<()>), String> {
    let mint_parsed: cdk::mint_url::MintUrl = mint_url
        .parse()
        .map_err(|e| format!("Invalid mint URL '{mint_url}': {e}"))?;
    let wallet = find_wallet_for_mint(&repo, &mint_parsed, mint_url).await?;
    let params = if is_mint_quote {
        WalletSubscription::Bolt11MintQuoteState(vec![quote_id])
    } else {
        WalletSubscription::Bolt11MeltQuoteState(vec![quote_id])
    };
    let mut active_sub = wallet
        .subscribe(params)
        .await
        .map_err(|e| format!("Failed to subscribe to quote on {mint_url}: {e}"))?;
    let (tx, rx) = mpsc::channel(32);
    let (cancel_tx, mut cancel_rx) = oneshot::channel::<()>();

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut cancel_rx => break,
                maybe_event = active_sub.recv() => {
                    let Some(event) = maybe_event else { break };
                    let mapped = match event.into_inner() {
                        NotificationPayload::MintQuoteBolt11Response(resp) => {
                            Some(NativeQuoteNotification::Mint(map_mint_state(resp.state)))
                        }
                        NotificationPayload::MeltQuoteBolt11Response(resp) => {
                            Some(NativeQuoteNotification::Melt(map_melt_state(resp.state)))
                        }
                        NotificationPayload::MeltQuoteBolt12Response(resp) => {
                            Some(NativeQuoteNotification::Melt(map_melt_state(resp.state)))
                        }
                        NotificationPayload::MeltQuoteOnchainResponse(resp) => {
                            Some(NativeQuoteNotification::Melt(map_melt_state(resp.state)))
                        }
                        _ => None,
                    };
                    if let Some(note) = mapped
                        && tx.send(note).await.is_err()
                    {
                        break;
                    }
                }
            }
        }
        drop(active_sub);
    });

    Ok((rx, cancel_tx))
}

/// Subscribe to NUT-17 proof state changes via CDK's native WebSocket / HTTP fallback.
pub async fn subscribe_proof_states_native(
    repo: Arc<WalletRepository>,
    mint_url: &str,
    y_values: Vec<String>,
) -> Result<(mpsc::Receiver<CashuProofStateEntry>, oneshot::Sender<()>), String> {
    let mint_parsed: cdk::mint_url::MintUrl = mint_url
        .parse()
        .map_err(|e| format!("Invalid mint URL '{mint_url}': {e}"))?;
    let wallet = find_wallet_for_mint(&repo, &mint_parsed, mint_url).await?;
    let mut active_sub = wallet
        .subscribe(WalletSubscription::ProofState(y_values))
        .await
        .map_err(|e| format!("Failed to subscribe to proof states on {mint_url}: {e}"))?;
    let (tx, rx) = mpsc::channel(64);
    let (cancel_tx, mut cancel_rx) = oneshot::channel::<()>();

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut cancel_rx => break,
                maybe_event = active_sub.recv() => {
                    let Some(event) = maybe_event else { break };
                    if let NotificationPayload::ProofState(ps) = event.into_inner() {
                        let entry = CashuProofStateEntry {
                            y_hex: ps.y.to_string(),
                            state: map_proof_state(ps.state),
                            witness: ps.witness.and_then(|w| serde_json::to_string(&w).ok()),
                        };
                        if tx.send(entry).await.is_err() {
                            break;
                        }
                    }
                }
            }
        }
        drop(active_sub);
    });

    Ok((rx, cancel_tx))
}
