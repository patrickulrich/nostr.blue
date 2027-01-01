//! Native (Desktop & FOSS Android) NUT-17 subscription bridge backed by CDK
//! `Wallet::subscribe` / `ActiveSubscription` (with bundled TLS roots and
//! proxy/Tor routing).

use std::sync::Arc;

use cdk::amount::Amount;
use cdk::nuts::{MeltQuoteState, MintQuoteState, NotificationPayload, State};
use cdk::wallet::{WalletRepository, WalletSubscription};
use nostrblue_protocol::cashu_types::{
    CashuMeltQuoteState, CashuMintQuoteState, CashuProofState, CashuProofStateEntry,
};
use tokio::sync::{mpsc, oneshot};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeQuoteNotification {
    Mint(CashuMintQuoteState),
    Melt(CashuMeltQuoteState),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeQuoteSubscriptionKind {
    Bolt11MintQuote,
    Bolt11MeltQuote,
    Bolt12MintQuote,
    Bolt12MeltQuote,
    OnchainMintQuote,
    OnchainMeltQuote,
    CustomMintQuote(String),
    CustomMeltQuote(String),
}

fn map_mint_state(s: MintQuoteState) -> CashuMintQuoteState {
    match s {
        MintQuoteState::Unpaid => CashuMintQuoteState::Unpaid,
        MintQuoteState::Paid => CashuMintQuoteState::Paid,
        MintQuoteState::Issued => CashuMintQuoteState::Issued,
    }
}

/// Derive quote status for BOLT12, NUT-30 on-chain, and custom mint quote
/// notifications, which carry `(amount_paid, amount_issued)` instead of a
/// `state` enum field on the wire.
fn map_amount_mint_state(amount_paid: Amount, amount_issued: Amount) -> CashuMintQuoteState {
    if amount_paid > amount_issued {
        CashuMintQuoteState::Paid
    } else if amount_issued > Amount::ZERO {
        CashuMintQuoteState::Issued
    } else {
        CashuMintQuoteState::Unpaid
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

fn normalize_custom_method(method: &str, suffix: &str) -> Result<String, String> {
    let trimmed = method.trim();
    let base = trimmed.strip_suffix(suffix).unwrap_or(trimmed).trim();
    if base.is_empty() {
        return Err("Custom NUT-17 subscription method cannot be empty".to_string());
    }
    Ok(base.to_string())
}

pub fn build_wallet_subscription(
    kind: NativeQuoteSubscriptionKind,
    quote_id: String,
) -> Result<WalletSubscription, String> {
    match kind {
        NativeQuoteSubscriptionKind::Bolt11MintQuote => {
            Ok(WalletSubscription::Bolt11MintQuoteState(vec![quote_id]))
        }
        NativeQuoteSubscriptionKind::Bolt11MeltQuote => {
            Ok(WalletSubscription::Bolt11MeltQuoteState(vec![quote_id]))
        }
        NativeQuoteSubscriptionKind::Bolt12MintQuote => {
            Ok(WalletSubscription::Bolt12MintQuoteState(vec![quote_id]))
        }
        NativeQuoteSubscriptionKind::Bolt12MeltQuote => {
            Ok(WalletSubscription::Bolt12MeltQuoteState(vec![quote_id]))
        }
        NativeQuoteSubscriptionKind::OnchainMintQuote => {
            Ok(WalletSubscription::MintQuoteOnchainState(vec![quote_id]))
        }
        NativeQuoteSubscriptionKind::OnchainMeltQuote => {
            Ok(WalletSubscription::MeltQuoteOnchainState(vec![quote_id]))
        }
        NativeQuoteSubscriptionKind::CustomMintQuote(method) => {
            let method = normalize_custom_method(&method, "_mint_quote")?;
            Ok(WalletSubscription::MintQuoteCustom(method, vec![quote_id]))
        }
        NativeQuoteSubscriptionKind::CustomMeltQuote(method) => {
            let method = normalize_custom_method(&method, "_melt_quote")?;
            Ok(WalletSubscription::MeltQuoteCustom(method, vec![quote_id]))
        }
    }
}

fn map_notification_payload(
    payload: NotificationPayload<String>,
) -> Option<NativeQuoteNotification> {
    match payload {
        NotificationPayload::MintQuoteBolt11Response(resp) => {
            Some(NativeQuoteNotification::Mint(map_mint_state(resp.state)))
        }
        NotificationPayload::MintQuoteBolt12Response(resp) => Some(NativeQuoteNotification::Mint(
            map_amount_mint_state(resp.amount_paid, resp.amount_issued),
        )),
        NotificationPayload::MintQuoteOnchainResponse(resp) => {
            Some(NativeQuoteNotification::Mint(map_amount_mint_state(
                resp.amount_paid,
                resp.amount_issued,
            )))
        }
        NotificationPayload::CustomMintQuoteResponse(_, resp) => {
            Some(NativeQuoteNotification::Mint(map_amount_mint_state(
                resp.amount_paid,
                resp.amount_issued,
            )))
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
        NotificationPayload::CustomMeltQuoteResponse(_, resp) => {
            Some(NativeQuoteNotification::Melt(map_melt_state(resp.state)))
        }
        NotificationPayload::ProofState(_) => None,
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

/// Subscribe to a BOLT11, BOLT12, NUT-30 on-chain, or custom mint/melt quote
/// via CDK's native WebSocket / HTTP fallback.
pub async fn subscribe_quote_native(
    repo: Arc<WalletRepository>,
    mint_url: &str,
    quote_id: String,
    kind: NativeQuoteSubscriptionKind,
) -> Result<(mpsc::Receiver<NativeQuoteNotification>, oneshot::Sender<()>), String> {
    let mint_parsed: cdk::mint_url::MintUrl = mint_url
        .parse()
        .map_err(|e| format!("Invalid mint URL '{mint_url}': {e}"))?;
    let wallet = find_wallet_for_mint(&repo, &mint_parsed, mint_url).await?;
    let params = build_wallet_subscription(kind, quote_id)?;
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
                    if let Some(note) = map_notification_payload(event.into_inner())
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

#[cfg(test)]
mod tests {
    use super::*;
    use cdk::nuts::{CurrencyUnit, PaymentMethod, SecretKey};
    use cdk_common::nut00::KnownMethod;
    use cdk_common::nut25::{MeltQuoteBolt12Response, MintQuoteBolt12Response};
    use cdk_common::nut30::{
        MeltQuoteOnchainFeeOption, MeltQuoteOnchainResponse, MintQuoteOnchainResponse,
    };
    use cdk_common::subscription::WalletParams;

    #[test]
    fn build_wallet_subscription_maps_all_nut17_quote_kinds() {
        let cases = [
            (
                NativeQuoteSubscriptionKind::Bolt11MintQuote,
                "bolt11_mint_quote",
            ),
            (
                NativeQuoteSubscriptionKind::Bolt11MeltQuote,
                "bolt11_melt_quote",
            ),
            (
                NativeQuoteSubscriptionKind::Bolt12MintQuote,
                "bolt12_mint_quote",
            ),
            (
                NativeQuoteSubscriptionKind::Bolt12MeltQuote,
                "bolt12_melt_quote",
            ),
            (
                NativeQuoteSubscriptionKind::OnchainMintQuote,
                "onchain_mint_quote",
            ),
            (
                NativeQuoteSubscriptionKind::OnchainMeltQuote,
                "onchain_melt_quote",
            ),
            (
                NativeQuoteSubscriptionKind::CustomMintQuote("voucher".to_string()),
                "voucher_mint_quote",
            ),
            (
                NativeQuoteSubscriptionKind::CustomMintQuote("voucher_mint_quote".to_string()),
                "voucher_mint_quote",
            ),
            (
                NativeQuoteSubscriptionKind::CustomMeltQuote("voucher".to_string()),
                "voucher_melt_quote",
            ),
        ];

        for (kind, expected_wire) in cases {
            let sub = build_wallet_subscription(kind, "q-123".to_string())
                .expect("valid subscription kind");
            let params: WalletParams = sub.into();
            assert_eq!(params.filters, vec!["q-123".to_string()]);
            assert_eq!(
                serde_json::to_value(&params.kind).unwrap(),
                serde_json::Value::String(expected_wire.to_string())
            );
        }

        assert!(
            build_wallet_subscription(
                NativeQuoteSubscriptionKind::CustomMintQuote("   ".to_string()),
                "q-123".to_string()
            )
            .is_err()
        );
        assert!(
            build_wallet_subscription(
                NativeQuoteSubscriptionKind::CustomMeltQuote("_melt_quote".to_string()),
                "q-123".to_string()
            )
            .is_err()
        );
    }

    #[test]
    fn map_notification_payload_handles_bolt12_and_onchain_mint_and_melt() {
        let pk = SecretKey::generate().public_key();

        let b12_unpaid = NotificationPayload::MintQuoteBolt12Response(MintQuoteBolt12Response {
            quote: "b12-1".to_string(),
            request: "lno1test".to_string(),
            amount: Some(Amount::from(500)),
            unit: CurrencyUnit::Sat,
            method: PaymentMethod::BOLT12,
            expiry: None,
            pubkey: pk,
            amount_paid: Amount::ZERO,
            amount_issued: Amount::ZERO,
            updated_at: 0,
        });
        assert_eq!(
            map_notification_payload(b12_unpaid),
            Some(NativeQuoteNotification::Mint(CashuMintQuoteState::Unpaid))
        );

        let b12_paid = NotificationPayload::MintQuoteBolt12Response(MintQuoteBolt12Response {
            quote: "b12-1".to_string(),
            request: "lno1test".to_string(),
            amount: Some(Amount::from(500)),
            unit: CurrencyUnit::Sat,
            method: PaymentMethod::BOLT12,
            expiry: None,
            pubkey: pk,
            amount_paid: Amount::from(500),
            amount_issued: Amount::ZERO,
            updated_at: 0,
        });
        assert_eq!(
            map_notification_payload(b12_paid),
            Some(NativeQuoteNotification::Mint(CashuMintQuoteState::Paid))
        );

        let onchain_issued =
            NotificationPayload::MintQuoteOnchainResponse(MintQuoteOnchainResponse {
                quote: "oc-1".to_string(),
                request: "bc1qtest".to_string(),
                unit: CurrencyUnit::Sat,
                method: PaymentMethod::Known(KnownMethod::Onchain),
                expiry: None,
                pubkey: pk,
                amount_paid: Amount::from(1000),
                amount_issued: Amount::from(1000),
                updated_at: 0,
            });
        assert_eq!(
            map_notification_payload(onchain_issued),
            Some(NativeQuoteNotification::Mint(CashuMintQuoteState::Issued))
        );

        let b12_melt = NotificationPayload::MeltQuoteBolt12Response(MeltQuoteBolt12Response {
            quote: "b12-m".to_string(),
            amount: Amount::from(200),
            fee_reserve: Amount::from(5),
            state: MeltQuoteState::Paid,
            expiry: 0,
            payment_preimage: Some("pre".to_string()),
            change: None,
            request: None,
            unit: Some(CurrencyUnit::Sat),
            method: PaymentMethod::BOLT12,
        });
        assert_eq!(
            map_notification_payload(b12_melt),
            Some(NativeQuoteNotification::Melt(CashuMeltQuoteState::Paid))
        );

        let onchain_melt =
            NotificationPayload::MeltQuoteOnchainResponse(MeltQuoteOnchainResponse {
                quote: "oc-m".to_string(),
                amount: Amount::from(50_000),
                unit: CurrencyUnit::Sat,
                method: PaymentMethod::Known(KnownMethod::Onchain),
                state: MeltQuoteState::Pending,
                expiry: 0,
                request: "bc1qtest".to_string(),
                fee_options: vec![MeltQuoteOnchainFeeOption {
                    fee_index: 0,
                    fee_reserve: Amount::from(500),
                    estimated_blocks: 3,
                }],
                selected_fee_index: Some(0),
                outpoint: None,
                change: None,
            });
        assert_eq!(
            map_notification_payload(onchain_melt),
            Some(NativeQuoteNotification::Melt(CashuMeltQuoteState::Pending))
        );
    }

    #[tokio::test]
    async fn proxied_native_subscriptions_never_dial_direct_websocket_to_mint() {
        use std::net::TcpListener;
        use std::str::FromStr;
        use std::sync::atomic::{AtomicUsize, Ordering};

        // Bind a mock mint listener on loopback and count any direct TCP connection.
        let mint_listener = TcpListener::bind("127.0.0.1:0").expect("bind mock mint");
        let mint_port = mint_listener.local_addr().unwrap().port();
        mint_listener
            .set_nonblocking(true)
            .expect("set nonblocking");
        let direct_hits = Arc::new(AtomicUsize::new(0));
        let stop_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let hits_bg = Arc::clone(&direct_hits);
        let stop_bg = Arc::clone(&stop_flag);
        let listener_thread = std::thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                if let Ok((stream, _)) = mint_listener.accept() {
                    hits_bg.fetch_add(1, Ordering::SeqCst);
                    drop(stream);
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        });

        // Reserve an ephemeral port and close it immediately to act as a fail-closed proxy.
        let dead_proxy = TcpListener::bind("127.0.0.1:0").expect("bind temp proxy port");
        let dead_proxy_port = dead_proxy.local_addr().unwrap().port();
        drop(dead_proxy);

        let mint_url_str = format!("http://127.0.0.1:{mint_port}");
        let proxy_spec = format!("http://127.0.0.1:{dead_proxy_port}");
        let mint_url = cdk::mint_url::MintUrl::from_str(&mint_url_str).unwrap();

        let dir = std::env::temp_dir().join(format!(
            "nostrblue-cashu-ws-proxy-test-{}",
            uuid::Uuid::new_v4()
        ));
        let (ls, _) = crate::localstore::EngineLocalstore::open(
            Some("testacct"),
            None,
            Some(dir.to_str().unwrap()),
            false,
            false,
        )
        .await
        .expect("open localstore");

        let repo = Arc::new(
            cdk::wallet::WalletRepositoryBuilder::new()
                .localstore(ls.erased())
                .seed([9u8; 64])
                .proxy_url(url::Url::parse(&proxy_spec).unwrap())
                .build()
                .await
                .expect("build repo"),
        );
        let cfg = crate::host::wallet_config_for_mint(&mint_url, Some(&proxy_spec))
            .expect("build proxied http-only wallet config");
        repo.get_or_create_wallet(mint_url, CurrencyUnit::Sat, Some(cfg))
            .await
            .expect("register proxied wallet");

        // Attempt both quote and proof-state subscriptions; neither may bypass the proxy.
        let sub1 = subscribe_quote_native(
            Arc::clone(&repo),
            &mint_url_str,
            "q-proxy-test".to_string(),
            NativeQuoteSubscriptionKind::Bolt11MintQuote,
        )
        .await;
        let sub2 = subscribe_proof_states_native(
            Arc::clone(&repo),
            &mint_url_str,
            vec!["02".repeat(33)],
        )
        .await;

        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        if let Ok((_rx, cancel)) = sub1 {
            let _ = cancel.send(());
        }
        if let Ok((_rx, cancel)) = sub2 {
            let _ = cancel.send(());
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        stop_flag.store(true, Ordering::Relaxed);
        let _ = listener_thread.join();
        drop(repo);
        ls.close();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(
            direct_hits.load(Ordering::SeqCst),
            0,
            "proxied native Cashu subscriptions must NEVER open direct clearnet connections to mint"
        );
    }
}
