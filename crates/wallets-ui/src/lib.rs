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
    if !req.kind.trim().eq_ignore_ascii_case("P2PK") {
        return Err(format!(
            "Unsupported NUT-10 spending condition kind '{}': only P2PK is supported for Blossom Cashu payments",
            req.kind
        ));
    }
    let data_pubkey_hex =
        nostrblue_protocol::cashu_types::parse_cashu_p2pk_pubkey_hex(&req.data)
            .map_err(|e| format!("Invalid NUT-10 P2PK data pubkey: {e}"))?;
    let mut locktime: Option<u64> = None;
    let mut pubkeys_hex: Vec<String> = Vec::new();
    let mut refund_keys_hex: Vec<String> = Vec::new();
    let mut num_sigs: Option<u64> = None;
    let mut num_sigs_refund: Option<u64> = None;
    let mut sig_all = false;
    let mut seen_sigflag = false;

    if let Some(ref tags) = req.tags {
        for tag in tags {
            if tag.is_empty() {
                return Err("Malformed empty NUT-10 P2PK tag".to_string());
            }
            match tag[0].as_str() {
                "pubkeys" => {
                    if tag.len() < 2 {
                        return Err("NUT-10 P2PK 'pubkeys' tag requires at least one key".to_string());
                    }
                    for raw_pk in &tag[1..] {
                        let parsed = nostrblue_protocol::cashu_types::parse_cashu_p2pk_pubkey_hex(
                            raw_pk,
                        )
                        .map_err(|e| format!("Invalid pubkey in NUT-10 'pubkeys' tag: {e}"))?;
                        pubkeys_hex.push(parsed);
                    }
                }
                "refund" => {
                    if tag.len() < 2 {
                        return Err("NUT-10 P2PK 'refund' tag requires at least one key".to_string());
                    }
                    for raw_pk in &tag[1..] {
                        let parsed = nostrblue_protocol::cashu_types::parse_cashu_p2pk_pubkey_hex(
                            raw_pk,
                        )
                        .map_err(|e| format!("Invalid pubkey in NUT-10 'refund' tag: {e}"))?;
                        refund_keys_hex.push(parsed);
                    }
                }
                "locktime" => {
                    if tag.len() != 2 || locktime.is_some() {
                        return Err("Invalid or duplicate NUT-10 P2PK 'locktime' tag".to_string());
                    }
                    let lt = tag[1]
                        .trim()
                        .parse::<u64>()
                        .map_err(|_| format!("Invalid NUT-10 locktime '{}'", tag[1]))?;
                    if lt == 0 {
                        return Err("NUT-10 locktime must be greater than 0".to_string());
                    }
                    locktime = Some(lt);
                }
                "n_sigs" => {
                    if tag.len() != 2 || num_sigs.is_some() {
                        return Err("Invalid or duplicate NUT-10 P2PK 'n_sigs' tag".to_string());
                    }
                    let n = tag[1]
                        .trim()
                        .parse::<u64>()
                        .map_err(|_| format!("Invalid NUT-10 n_sigs '{}'", tag[1]))?;
                    if n == 0 {
                        return Err("NUT-10 n_sigs must be at least 1".to_string());
                    }
                    num_sigs = Some(n);
                }
                "n_sigs_refund" => {
                    if tag.len() != 2 || num_sigs_refund.is_some() {
                        return Err(
                            "Invalid or duplicate NUT-10 P2PK 'n_sigs_refund' tag".to_string()
                        );
                    }
                    let n = tag[1]
                        .trim()
                        .parse::<u64>()
                        .map_err(|_| format!("Invalid NUT-10 n_sigs_refund '{}'", tag[1]))?;
                    if n == 0 {
                        return Err("NUT-10 n_sigs_refund must be at least 1".to_string());
                    }
                    num_sigs_refund = Some(n);
                }
                "sigflag" => {
                    if tag.len() != 2 || seen_sigflag {
                        return Err("Invalid or duplicate NUT-10 P2PK 'sigflag' tag".to_string());
                    }
                    seen_sigflag = true;
                    match tag[1].trim() {
                        "SIG_INPUTS" => sig_all = false,
                        "SIG_ALL" => sig_all = true,
                        other => {
                            return Err(format!("Unsupported NUT-10 sigflag '{other}'"));
                        }
                    }
                }
                unknown => {
                    return Err(format!(
                        "Unsupported NUT-10 P2PK tag '{unknown}' in Blossom payment request"
                    ));
                }
            }
        }
    }

    Ok(nostrblue_protocol::cashu_types::CashuSpendingConditionsSpec {
        data_pubkey_hex,
        locktime,
        pubkeys_hex: (!pubkeys_hex.is_empty()).then_some(pubkeys_hex),
        refund_keys_hex: (!refund_keys_hex.is_empty()).then_some(refund_keys_hex),
        num_sigs,
        sig_all,
        num_sigs_refund,
    })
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
