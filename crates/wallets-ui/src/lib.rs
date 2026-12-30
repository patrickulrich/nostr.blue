//! Self-custodial multi-asset wallet UI, stores, and payment rails
//! (`nostrblue-wallets-ui`): Cashu, Scruple, Spark Lightning, and Bitcoin Cash.
//!
//! Excluded 100% from Google Play (`playstore`) builds.

#![allow(non_snake_case)]

use std::sync::Once;

#[cfg(any(feature = "cashu", feature = "scruple", feature = "bch", feature = "spark"))]
use dioxus::prelude::*;
#[cfg(feature = "cashu")]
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
            lifecycle::register_cashu_reclaim_hook(cashu_reclaim_proof);
            lifecycle::register_cashu_blossom_pay_hook(cashu_blossom_pay);
        }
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
            feature = "spark"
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
}
