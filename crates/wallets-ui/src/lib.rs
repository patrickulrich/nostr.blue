//! Self-custodial multi-asset wallet UI, stores, and payment rails
//! (`nostrblue-wallets-ui`): Cashu, Scruple, Spark Lightning, and Bitcoin Cash.
//!
//! Excluded 100% from Google Play (`playstore`) builds.

#![allow(non_snake_case)]

use std::sync::Once;

#[cfg(any(
    feature = "cashu",
    feature = "scruple",
    feature = "bch",
    feature = "spark",
    feature = "btc"
))]
use dioxus::prelude::*;
#[cfg(any(feature = "cashu", feature = "btc"))]
use std::sync::Arc;

pub use nostrblue_core::stores::relay;
pub use nostrblue_core::{error, lifecycle, map_query, platform, route_paths, utils};

pub mod components;
pub mod hooks;
pub mod routes;
pub mod services;
pub mod stores;

static STORE_PORTS_INIT: Once = Once::new();
static INIT: Once = Once::new();

#[cfg(feature = "cashu")]
struct WalletsCashuEcashPort;

#[cfg(feature = "cashu")]
impl lifecycle::CashuEcashPort for WalletsCashuEcashPort {
    fn get_mints_with_balances(&self) -> Vec<(String, u64)> {
        stores::cashu::get_mints()
            .into_iter()
            .map(|m| {
                let bal = stores::cashu::get_mint_spendable_balance(&m);
                (m, bal)
            })
            .collect()
    }

    fn send_tokens(
        &self,
        mint: String,
        amount: u64,
    ) -> lifecycle::LocalBoxFuture<'static, Result<String, String>> {
        Box::pin(async move { stores::cashu::send::send_tokens(mint, amount).await })
    }

    fn receive_tokens(
        &self,
        token: String,
    ) -> lifecycle::LocalBoxFuture<'static, Result<u64, String>> {
        Box::pin(async move { stores::cashu::receive::receive_tokens(token).await })
    }
}

#[cfg(feature = "cashu")]
fn select_bolt12_candidate_mint(
    candidates: &[(String, u64, bool)],
    needed_sats: u64,
) -> Option<String> {
    candidates
        .iter()
        .filter(|(_, spendable, _)| *spendable >= needed_sats)
        .max_by_key(|(_, spendable, advertises_bolt12)| (*advertises_bolt12, *spendable))
        .map(|(mint, _, _)| mint.clone())
}

#[cfg(feature = "cashu")]
struct WalletsCashuBolt12PayPort;

#[cfg(feature = "cashu")]
impl lifecycle::CashuBolt12PayPort for WalletsCashuBolt12PayPort {
    fn has_spendable_balance(&self) -> bool {
        if dioxus::core::Runtime::try_current().is_none() {
            return false;
        }
        let status_ok = matches!(
            *stores::cashu::WALLET_STATUS.peek(),
            stores::cashu::WalletStatus::Ready | stores::cashu::WalletStatus::Recovering
        );
        if !status_ok {
            return false;
        }
        stores::cashu_cdk_bridge::WALLET_BALANCES.peek().available > 0
            || stores::cashu::get_mints()
                .iter()
                .any(|m| stores::cashu::get_mint_spendable_balance(m) > 0)
    }

    fn pay_bolt12_non_zap(
        &self,
        offer: String,
        amount_msat: Option<u64>,
    ) -> lifecycle::LocalBoxFuture<'static, Result<lifecycle::CashuBolt12PayReceipt, String>> {
        Box::pin(async move {
            let validated =
                stores::cashu::validate_bolt12_nut25_melt_input(&offer, amount_msat, "sat")?;
            let needed_sats = validated
                .effective_msat
                .map(|msat| msat / 1000)
                .unwrap_or(1)
                .max(1);
            let candidates: Vec<(String, u64, bool)> = stores::cashu::get_mints()
                .into_iter()
                .map(|mint| {
                    let spendable = stores::cashu::get_mint_spendable_balance(&mint);
                    let advertises_bolt12 = stores::cashu::peek_mint_capabilities(&mint)
                        .is_some_and(|caps| {
                            caps.melt_methods
                                .iter()
                                .any(|(method, unit)| method == "bolt12" && unit == "sat")
                        });
                    (mint, spendable, advertises_bolt12)
                })
                .collect();
            let mint_url = select_bolt12_candidate_mint(&candidates, needed_sats).ok_or_else(
                || {
                    format!(
                        "No Cashu mint has at least {needed_sats} spendable sats to pay this BOLT12 offer."
                    )
                },
            )?;
            let res =
                stores::cashu::pay_bolt12_offer_non_zap(mint_url, "sat", offer, amount_msat)
                    .await?;
            match res.outcome {
                stores::cashu::MeltExecutionOutcome::Paid { preimage, fee_paid } => {
                    Ok(lifecycle::CashuBolt12PayReceipt {
                        preimage,
                        amount_sats: res.quote.amount,
                        fee_paid_sats: fee_paid,
                    })
                }
                stores::cashu::MeltExecutionOutcome::Pending { quote_id, .. } => Err(format!(
                    "Cashu BOLT12 melt quote {quote_id} is still pending; check Cashu Wallet pending quotes."
                )),
                stores::cashu::MeltExecutionOutcome::Ambiguous { quote_id, reason } => Err(format!(
                    "Cashu BOLT12 melt quote {quote_id} status is ambiguous ({reason}); reconcile before retrying."
                )),
                stores::cashu::MeltExecutionOutcome::Failed { reason } => Err(reason),
            }
        })
    }
}

#[cfg(feature = "btc")]
struct WalletsBtcOnChainPort;

#[cfg(feature = "btc")]
impl lifecycle::BtcOnChainPort for WalletsBtcOnChainPort {
    fn balances(&self) -> (Option<u64>, Option<u64>) {
        if dioxus::core::Runtime::try_current().is_none() {
            return (None, None);
        }
        use stores::btc::{BtcOnChainStoreStateStoreExt, BTC_ONCHAIN_WALLET};
        use stores::wallet_balance_cache::{CachedWalletBalancesStoreExt, CACHED_WALLET_BALANCES};
        let st = BTC_ONCHAIN_WALLET.resolve();
        if *st.initialized().peek() {
            let funding = if *st.funding_key_ready().peek() {
                Some(
                    st.funding_confirmed_sats()
                        .peek()
                        .saturating_add(*st.funding_unconfirmed_sats().peek()),
                )
            } else {
                None
            };
            let nipbc = Some(
                st.nipbc_confirmed_sats()
                    .peek()
                    .saturating_add(*st.nipbc_unconfirmed_sats().peek()),
            );
            (funding, nipbc)
        } else {
            let cached = CACHED_WALLET_BALANCES.resolve();
            (
                *cached.btc_onchain_funding_sats().peek(),
                *cached.btc_onchain_nipbc_sats().peek(),
            )
        }
    }

    fn active_mode(&self) -> nostrblue_core::stores::ui::settings_store::OnchainBtcWalletMode {
        stores::btc::active_mode_peek()
    }

    fn fetch_fee_tiers(
        &self,
    ) -> lifecycle::LocalBoxFuture<'static, Result<lifecycle::BtcFeeTiers, String>> {
        Box::pin(async move { stores::btc::fetch_live_fee_tiers().await })
    }

    fn preview_onchain_send(
        &self,
        mode: nostrblue_core::stores::ui::settings_store::OnchainBtcWalletMode,
        outputs: Vec<(String, u64)>,
        fee_rate_sat_vb: f64,
    ) -> lifecycle::LocalBoxFuture<'static, Result<lifecycle::BtcOnChainSendPreview, String>> {
        Box::pin(async move {
            stores::btc::preview_send_for_port(mode, outputs, fee_rate_sat_vb).await
        })
    }

    fn execute_onchain_send(
        &self,
        mode: nostrblue_core::stores::ui::settings_store::OnchainBtcWalletMode,
        outputs: Vec<(String, u64)>,
        fee_rate_sat_vb: f64,
        approved_max_fee_sats: u64,
    ) -> lifecycle::LocalBoxFuture<'static, Result<lifecycle::BtcOnChainSendOutcome, String>> {
        Box::pin(async move {
            stores::btc::execute_send_for_port(
                mode,
                outputs,
                fee_rate_sat_vb,
                approved_max_fee_sats,
            )
            .await
        })
    }
}

#[cfg(feature = "btc")]
fn btc_logout_reset_hook(_pubkey: Option<&str>) {
    stores::btc::reset_btc_wallet_memory();
}

#[cfg(feature = "btc")]
fn btc_purge_account_hook(pubkey_hex: String) -> lifecycle::SendBoxFuture<'static, ()> {
    Box::pin(async move {
        stores::btc::purge_account_blobs(&pubkey_hex).await;
    })
}

#[cfg(feature = "cashu")]
fn cashu_reclaim_proof(
    proof: nostr_blossom::client::BlossomPaymentProof,
) -> lifecycle::LocalBoxFuture<'static, ()> {
    Box::pin(async move {
        match stores::cashu::receive::receive_tokens(proof.proof).await {
            Ok(reclaimed_sats) => {
                log::info!(
                    "Reclaimed {} sats from unconsumed Blossom Cashu payment proof",
                    reclaimed_sats
                );
            }
            Err(e) => {
                log::debug!(
                    "Blossom Cashu proof reclaim did not recover funds (likely already redeemed): {e}"
                );
            }
        }
    })
}

#[cfg(feature = "cashu")]
fn nut10_request_to_spending_conditions(
    req: &nostrblue_protocol::nips::cashu_req::CashuNut10SecretRequest,
) -> Result<nostrblue_protocol::cashu_types::CashuSpendingConditionsSpec, String> {
    nostrblue_protocol::cashu_types::nut10_request_to_spending_conditions(req)
}

#[cfg(feature = "cashu")]
fn cashu_blossom_pay(
    mints: Vec<String>,
    amount: u64,
    nut10: Option<nostrblue_protocol::nips::cashu_req::CashuNut10SecretRequest>,
) -> lifecycle::LocalBoxFuture<'static, Result<nostr_blossom::client::BlossomPaymentProof, String>> {
    Box::pin(async move {
        let mint = mints
            .iter()
            .find(|m| stores::cashu::get_mint_spendable_balance(m) >= amount)
            .ok_or_else(|| {
                format!(
                    "No accepted mint with sufficient spendable balance. Server accepts: {}",
                    mints.join(", ")
                )
            })?
            .clone();
        let has_nut10 = nut10.is_some();
        let token = match nut10 {
            Some(ref req) => {
                let spec = nut10_request_to_spending_conditions(req)?;
                // NUT-24 servers swap/redeem P2PK-locked tokens at the mint, so
                // `send_tokens_with_conditions` (`include_fee: true`) covers the
                // server's redemption input fee while `use_p2bk: false` preserves
                // the exact NUT-11 P2PK pubkey requested by the server.
                stores::cashu::send::send_tokens_with_conditions(mint, amount, spec, false).await?
            }
            None => stores::cashu::send::send_tokens(mint, amount).await?,
        };
        if !token.starts_with("cashuB") {
            // Only self-reclaim unlocked bearer tokens; P2PK-locked tokens to the
            // server cannot be self-reclaimed without the server's signature.
            if !has_nut10 {
                let _ = stores::cashu::receive::receive_tokens(token).await;
            }
            return Err("Mint returned non-V4 token; NUT-24 requires cashuB (V4) token".into());
        }
        Ok(nostr_blossom::client::BlossomPaymentProof {
            method: "cashu".to_string(),
            proof: token,
        })
    })
}

#[cfg(any(feature = "btc", feature = "bch", feature = "spark", feature = "scruple"))]
fn wallets_funds_key_changed_hook() -> lifecycle::LocalBoxFuture<'static, ()> {
    Box::pin(async {
        #[cfg(feature = "btc")]
        stores::btc::init::rekey_on_funds_key_change().await;
        #[cfg(feature = "bch")]
        stores::bch::init::rekey_on_funds_key_change().await;
        #[cfg(feature = "spark")]
        stores::spark::init::rekey_on_funds_key_change().await;
        #[cfg(feature = "scruple")]
        stores::scruple::init::rekey_on_funds_key_change().await;
    })
}

/// Idempotently register lightweight wallet runtime store ports, Blossom Cashu
/// pay/reclaim hooks, and app-wide terms propagation into `nostrblue-core`.
///
/// Safe to invoke unconditionally at boot without pulling `/wallet` UI
/// components into `main.wasm` (`stores/*` are already statically linked for
/// login auto-load, settlement ports, and notification cards).
pub fn register_store_ports() {
    STORE_PORTS_INIT.call_once(|| {
        lifecycle::register_app_terms_accepted_hook(|pk| {
            #[cfg(not(any(feature = "cashu", feature = "bch", feature = "spark")))]
            let _ = pk;
            #[cfg(feature = "cashu")]
            {
                if dioxus::core::Runtime::try_current().is_some() {
                    *stores::cashu::TERMS_ACCEPTED.write() = Some(true);
                }
                if let Some(pk_str) = pk {
                    let _ = platform::storage::set(&format!("cashu_terms_accepted/{pk_str}"), &true);
                }
            }
            #[cfg(feature = "bch")]
            {
                use stores::bch::BchWalletStoreStoreExt;
                if dioxus::core::Runtime::try_current().is_some() {
                    stores::bch::BCH_WALLET
                        .resolve()
                        .terms_accepted()
                        .set(Some(true));
                }
                if let Some(pk_str) = pk {
                    let _ = platform::storage::set(&format!("bch_terms_accepted/{pk_str}"), &true);
                }
            }
            #[cfg(feature = "spark")]
            {
                use stores::spark::SparkWalletStoreStoreExt;
                if dioxus::core::Runtime::try_current().is_some() {
                    stores::spark::SPARK_WALLET
                        .resolve()
                        .terms_accepted()
                        .set(Some(true));
                }
                if let Some(pk_str) = pk {
                    let _ = platform::storage::set(&format!("spark_terms_accepted/{pk_str}"), &true);
                }
            }
        });

        #[cfg(feature = "cashu")]
        {
            lifecycle::register_cashu_ecash_port(Arc::new(WalletsCashuEcashPort));
            lifecycle::register_cashu_bolt12_pay_port(Arc::new(WalletsCashuBolt12PayPort));
            lifecycle::register_cashu_reclaim_hook(cashu_reclaim_proof);
            lifecycle::register_cashu_blossom_pay_hook(cashu_blossom_pay);
        }

        #[cfg(feature = "btc")]
        {
            lifecycle::register_btc_onchain_port(Arc::new(WalletsBtcOnChainPort));
            lifecycle::register_logout_sync_hook(btc_logout_reset_hook);
            lifecycle::register_vault_lock_hook(stores::btc::reset_btc_wallet_memory);
            lifecycle::register_session_clear_hook(stores::btc::reset_btc_wallet_memory);
            lifecycle::register_account_purge_async_hook(btc_purge_account_hook);
        }

        #[cfg(any(feature = "btc", feature = "bch", feature = "spark", feature = "scruple"))]
        lifecycle::register_vertical_funds_key_changed_hook(wallets_funds_key_changed_hook);
    });
}

/// Idempotently register all built-in wallet runtime ports and UI embed
/// renderers into `nostrblue-core` / `nostrblue-shared-ui`.
pub fn init() {
    register_store_ports();
    INIT.call_once(|| {
        #[cfg(feature = "cashu")]
        {
            nostrblue_shared_ui::register_cashu_send_lightning_modal_renderer(|props| {
                rsx! {
                    components::cashu::CashuSendLightningModal {
                        initial_invoice: Some(props.initial_invoice),
                        on_close: props.on_close,
                    }
                }
            });
            nostrblue_shared_ui::register_cashu_token_renderer(|token| {
                rsx! {
                    components::cashu::CashuTokenCard { token }
                }
            });
        }

        #[cfg(any(
            feature = "cashu",
            feature = "scruple",
            feature = "bch",
            feature = "spark",
            feature = "btc"
        ))]
        nostrblue_shared_ui::register_clink_offer_renderer(|offer_bech32| {
            rsx! {
                components::clink::ClinkOfferCard { offer_bech32 }
            }
        });

        #[cfg(feature = "scruple")]
        nostrblue_shared_ui::register_scruplepay_checkout_modal_renderer(|props| {
            rsx! {
                components::scruple::ScruplePayCheckoutModal {
                    open: props.open,
                    origin: props.origin,
                    invoice_id: props.invoice_id,
                    expected_grains: props.expected_grains,
                    on_close: props.on_close,
                    on_settled: props.on_settled,
                }
            }
        });
    });
}

#[cfg(all(test, feature = "cashu"))]
mod blossom_nut10_tests {
    use super::*;
    use nostrblue_protocol::cashu_types::derive_cashu_compressed_pubkey_hex;
    use nostrblue_protocol::nips::cashu_req::CashuNut10SecretRequest;

    #[test]
    fn nut10_p2pk_request_parses_all_supported_tags_and_rejects_invalid() {
        let pk1 = derive_cashu_compressed_pubkey_hex(&"11".repeat(32)).unwrap();
        let pk2 = derive_cashu_compressed_pubkey_hex(&"22".repeat(32)).unwrap();
        let refund_pk = derive_cashu_compressed_pubkey_hex(&"33".repeat(32)).unwrap();

        let valid = CashuNut10SecretRequest {
            kind: "P2PK".to_string(),
            data: pk1.clone(),
            tags: Some(vec![
                vec!["pubkeys".into(), pk2.clone()],
                vec!["refund".into(), refund_pk.clone()],
                vec!["locktime".into(), "1800000000".into()],
                vec!["n_sigs".into(), "2".into()],
                vec!["n_sigs_refund".into(), "1".into()],
                vec!["sigflag".into(), "SIG_ALL".into()],
            ]),
        };
        let spec = nut10_request_to_spending_conditions(&valid).expect("valid P2PK nut10");
        assert_eq!(spec.data_pubkey_hex, pk1);
        assert_eq!(spec.pubkeys_hex, Some(vec![pk2]));
        assert_eq!(spec.refund_keys_hex, Some(vec![refund_pk]));
        assert_eq!(spec.locktime, Some(1_800_000_000));
        assert_eq!(spec.num_sigs, Some(2));
        assert_eq!(spec.num_sigs_refund, Some(1));
        assert!(spec.sig_all);

        // Non-P2PK (HTLC) MUST be rejected rather than silently sending unlocked bearer tokens.
        let htlc = CashuNut10SecretRequest {
            kind: "HTLC".to_string(),
            data: "aa".repeat(32),
            tags: None,
        };
        assert!(nut10_request_to_spending_conditions(&htlc).is_err());

        // Unknown tags MUST be rejected (fail closed).
        let unknown_tag = CashuNut10SecretRequest {
            kind: "P2PK".to_string(),
            data: pk1.clone(),
            tags: Some(vec![vec!["custom_ext".into(), "foo".into()]]),
        };
        assert!(nut10_request_to_spending_conditions(&unknown_tag).is_err());

        // Malformed pubkey MUST be rejected.
        let bad_pk = CashuNut10SecretRequest {
            kind: "P2PK".to_string(),
            data: "not-a-pubkey".to_string(),
            tags: None,
        };
        assert!(nut10_request_to_spending_conditions(&bad_pk).is_err());

        // Invalid sigflag MUST be rejected.
        let bad_sigflag = CashuNut10SecretRequest {
            kind: "P2PK".to_string(),
            data: pk1,
            tags: Some(vec![vec!["sigflag".into(), "SIG_UNKNOWN".into()]]),
        };
        assert!(nut10_request_to_spending_conditions(&bad_sigflag).is_err());
    }

    #[test]
    fn bolt12_candidate_mint_selection_prefers_bolt12_capable_and_funded_mints() {
        let candidates = vec![
            ("https://mint-a.example".to_string(), 50_000, false),
            ("https://mint-b.example".to_string(), 10_000, true),
            ("https://mint-c.example".to_string(), 25_000, true),
        ];
        // Prefers BOLT12-capable mint with highest balance when >= needed_sats
        assert_eq!(
            select_bolt12_candidate_mint(&candidates, 5_000).as_deref(),
            Some("https://mint-c.example")
        );
        // Falls back to funded mint when BOLT12-capable mints don't cover needed_sats
        assert_eq!(
            select_bolt12_candidate_mint(&candidates, 40_000).as_deref(),
            Some("https://mint-a.example")
        );
        // Returns None when no mint can cover needed_sats
        assert_eq!(select_bolt12_candidate_mint(&candidates, 100_000), None);
    }
}

#[cfg(all(test, feature = "btc"))]
mod btc_port_tests {
    use super::*;
    use lifecycle::BtcOnChainPort;
    use nostrblue_core::stores::ui::settings_store::OnchainBtcWalletMode;

    #[test]
    fn btc_onchain_port_defaults_safely_outside_dioxus_runtime() {
        let port = WalletsBtcOnChainPort;
        assert_eq!(port.balances(), (None, None));
        assert_eq!(port.active_mode(), OnchainBtcWalletMode::FundingKey);
    }
}
