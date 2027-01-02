//! Crash-safe Internal Bitcoin Move (`Spark ↔ Cashu ↔ NWC` & `CLINK Debit → Spark/Cashu/NWC`).
//!
//! Creates a destination Lightning invoice first (persisting Cashu mint quotes
//! upfront in `PENDING_MINT_QUOTES` / kind `7374` before any funds leave the
//! source wallet), validates the invoice strictly against `expected_sats`,
//! displays [`PreSendReviewModal`], pays through the unified payment
//! coordinator with `Ambiguous` retry-lock safety, and claims Cashu proofs.

use dioxus::prelude::*;
use nostrblue_core::services::payments::asset::PaymentAsset;
use nostrblue_core::services::payments::coordinator::{
    self, CoordinatorPayOutcome, PaymentTarget,
};
#[cfg(feature = "btc")]
use nostrblue_protocol::nip99_commerce::format_market_price_compact;
use nostrblue_protocol::nip99_commerce::format_sats_exact;
use nostrblue_protocol::wallet_keys::rail_ids;

use crate::components::icons::{AlertTriangleIcon, ArrowsExchangeIcon, CheckCircleIcon};
#[cfg(feature = "btc")]
use crate::components::icons::{BitcoinIcon, ShieldIcon, ZapIcon};
#[cfg(feature = "btc")]
use crate::components::CopyButton;
use crate::components::wallet_shared::{
    format_btc_fiat_reactive, AmountAsset, PreSendReviewDetails, PreSendReviewModal,
    WalletAmountInput,
};
#[cfg(feature = "btc")]
use crate::components::wallet_shared::{
    active_fiat_currency_reactive, is_balance_hidden, truncate_middle,
};
use crate::stores::{clink_store, nwc_store};
use crate::utils::bolt11::{validate_invoice, InvoiceExpectation};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BtcSource {
    #[cfg(feature = "spark")]
    Spark,
    #[cfg(feature = "cashu")]
    Cashu,
    Nwc,
    ClinkDebit,
}

impl BtcSource {
    fn label(self) -> &'static str {
        match self {
            #[cfg(feature = "spark")]
            Self::Spark => "Spark Lightning",
            #[cfg(feature = "cashu")]
            Self::Cashu => "Cashu eCash",
            Self::Nwc => "NWC (NIP-47)",
            Self::ClinkDebit => "CLINK Debit",
        }
    }

    fn rail_id(self) -> &'static str {
        match self {
            #[cfg(feature = "spark")]
            Self::Spark => rail_ids::SPARK,
            #[cfg(feature = "cashu")]
            Self::Cashu => rail_ids::CASHU_LIGHTNING,
            Self::Nwc => rail_ids::NWC,
            Self::ClinkDebit => rail_ids::CLINK_DEBIT,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BtcDest {
    #[cfg(feature = "spark")]
    Spark,
    #[cfg(feature = "cashu")]
    Cashu,
    Nwc,
}

impl BtcDest {
    fn label(self) -> &'static str {
        match self {
            #[cfg(feature = "spark")]
            Self::Spark => "Spark Lightning",
            #[cfg(feature = "cashu")]
            Self::Cashu => "Cashu eCash",
            Self::Nwc => "NWC (NIP-47)",
        }
    }

    fn matches_source(self, src: BtcSource) -> bool {
        match (self, src) {
            #[cfg(feature = "spark")]
            (Self::Spark, BtcSource::Spark) => true,
            #[cfg(feature = "cashu")]
            (Self::Cashu, BtcSource::Cashu) => true,
            (Self::Nwc, BtcSource::Nwc) => true,
            _ => false,
        }
    }
}

#[derive(Clone, Debug)]
struct PreparedMove {
    source: BtcSource,
    dest: BtcDest,
    sats: u64,
    bolt11: String,
    #[cfg(feature = "cashu")]
    cashu_dest_quote: Option<(String, String)>, // (mint_url, quote_id)
}

#[component]
pub fn BitcoinMovePanel() -> Element {
    let available_sources: Vec<BtcSource> = {
        let mut v = Vec::new();
        #[cfg(feature = "spark")]
        if crate::stores::spark::is_wallet_ready() {
            v.push(BtcSource::Spark);
        }
        #[cfg(feature = "cashu")]
        if matches!(
            *crate::stores::cashu::WALLET_STATUS.read(),
            crate::stores::cashu::WalletStatus::Ready
        ) {
            v.push(BtcSource::Cashu);
        }
        if nwc_store::is_connected() {
            v.push(BtcSource::Nwc);
        }
        if *crate::stores::nostr_client::HAS_SIGNER.read()
            && clink_store::active_debit_entry_tracked().is_some()
        {
            v.push(BtcSource::ClinkDebit);
        }
        v
    };

    let available_dests: Vec<BtcDest> = {
        let mut v = Vec::new();
        #[cfg(feature = "spark")]
        if crate::stores::spark::is_wallet_ready() {
            v.push(BtcDest::Spark);
        }
        #[cfg(feature = "cashu")]
        if matches!(
            *crate::stores::cashu::WALLET_STATUS.read(),
            crate::stores::cashu::WalletStatus::Ready
        ) && !crate::stores::cashu::get_mints().is_empty()
        {
            v.push(BtcDest::Cashu);
        }
        if nwc_store::is_connected() {
            v.push(BtcDest::Nwc);
        }
        v
    };

    let mut source = use_signal(|| available_sources.first().copied());
    let mut dest = use_signal(|| {
        let first_src = available_sources.first().copied();
        available_dests
            .iter()
            .copied()
            .find(|d| first_src.is_none_or(|s| !d.matches_source(s)))
            .or_else(|| available_dests.first().copied())
    });

    // Keep source/dest valid as wallets connect/disconnect.
    if source.peek().is_none() && !available_sources.is_empty() {
        source.set(available_sources.first().copied());
    }
    if dest.peek().is_none() && !available_dests.is_empty() {
        let s = *source.peek();
        dest.set(
            available_dests
                .iter()
                .copied()
                .find(|d| s.is_none_or(|src| !d.matches_source(src)))
                .or_else(|| available_dests.first().copied()),
        );
    }

    let amount_sats = use_signal(|| Option::<u64>::None);
    let mut preparing = use_signal(|| false);
    let mut executing = use_signal(|| false);
    let mut prepared = use_signal(|| Option::<PreparedMove>::None);
    let mut review_open = use_signal(|| false);
    let mut review_details = use_signal(|| Option::<PreSendReviewDetails>::None);
    let mut error_msg = use_signal(|| Option::<String>::None);
    let mut success_msg = use_signal(|| Option::<String>::None);
    let mut ambiguous_warning = use_signal(|| Option::<String>::None);

    let cur_src = *source.read();
    let cur_dst = *dest.read();
    let same_wallet = matches!((cur_src, cur_dst), (Some(s), Some(d)) if d.matches_source(s));

    let max_for_source: Option<u64> = match cur_src {
        #[cfg(feature = "spark")]
        Some(BtcSource::Spark) => {
            use crate::stores::spark::{SparkWalletStoreStoreExt, SPARK_WALLET};
            Some(*SPARK_WALLET.resolve().balance_sats().read())
        }
        #[cfg(feature = "cashu")]
        Some(BtcSource::Cashu) => Some(crate::stores::cashu_cdk_bridge::WALLET_BALANCES.read().available),
        Some(BtcSource::Nwc) => (*nwc_store::NWC_BALANCE.read()).map(|m| m / 1000),
        Some(BtcSource::ClinkDebit) | None => None,
    };

    rsx! {
        div { class: "space-y-5",
            {
                #[cfg(feature = "btc")]
                {
                    rsx! { NipBcToFundingSweepCard {} }
                }
                #[cfg(not(feature = "btc"))]
                {
                    rsx! {}
                }
            }

            div { class: "rounded-2xl border border-border bg-card p-5 space-y-5 shadow-xs",
            div { class: "flex items-start gap-3",
                div { class: "w-9 h-9 rounded-full bg-orange-500/12 text-orange-600 dark:text-orange-400 flex items-center justify-center shrink-0",
                    ArrowsExchangeIcon { class: "w-4 h-4".to_string() }
                }
                div { class: "space-y-1",
                    h3 { class: "text-base font-bold text-foreground", "Move Bitcoin Between Wallets" }
                    p { class: "text-xs text-muted-foreground leading-relaxed",
                        "Rebalance instantaneously over Lightning between Spark, Cashu eCash, NWC, and CLINK Debits. Cashu destination quotes are saved upfront for crash recovery."
                    }
                }
            }

            if available_sources.is_empty() || available_dests.is_empty() || (available_sources.len() == 1 && available_dests.len() == 1 && same_wallet) {
                div { class: "rounded-xl border border-dashed border-border bg-muted/30 p-5 text-center space-y-1.5",
                    p { class: "text-sm font-medium text-foreground", "Connect at least two Bitcoin wallets to move funds" }
                    p { class: "text-xs text-muted-foreground",
                        "Set up Spark, Cashu eCash, NWC, or CLINK Debit in the tabs above to rebalance between them."
                    }
                }
            } else {
                div { class: "grid grid-cols-1 sm:grid-cols-2 gap-4",
                    div { class: "space-y-2",
                        label { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground", "From (Source)" }
                        div { class: "space-y-1.5",
                            for s in available_sources.iter().copied() {
                                {
                                    let active = cur_src == Some(s);
                                    rsx! {
                                        button {
                                            key: "src-{s.label()}",
                                            r#type: "button",
                                            class: if active {
                                                "w-full px-3.5 py-2.5 rounded-xl border-2 border-orange-500 bg-orange-500/5 text-start text-xs font-semibold text-foreground cursor-pointer"
                                            } else {
                                                "w-full px-3.5 py-2.5 rounded-xl border border-border bg-background hover:bg-accent text-start text-xs font-medium text-foreground cursor-pointer"
                                            },
                                            onclick: move |_| {
                                                source.set(Some(s));
                                                error_msg.set(None);
                                                success_msg.set(None);
                                            },
                                            "{s.label()}"
                                        }
                                    }
                                }
                            }
                        }
                    }

                    div { class: "space-y-2",
                        label { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground", "To (Destination)" }
                        div { class: "space-y-1.5",
                            for d in available_dests.iter().copied() {
                                {
                                    let active = cur_dst == Some(d);
                                    let disabled_same = cur_src.is_some_and(|s| d.matches_source(s));
                                    rsx! {
                                        button {
                                            key: "dst-{d.label()}",
                                            r#type: "button",
                                            disabled: disabled_same,
                                            class: if active && !disabled_same {
                                                "w-full px-3.5 py-2.5 rounded-xl border-2 border-emerald-500 bg-emerald-500/5 text-start text-xs font-semibold text-foreground cursor-pointer"
                                            } else {
                                                "w-full px-3.5 py-2.5 rounded-xl border border-border bg-background hover:bg-accent text-start text-xs font-medium text-foreground cursor-pointer disabled:opacity-40 disabled:cursor-not-allowed"
                                            },
                                            onclick: move |_| {
                                                dest.set(Some(d));
                                                error_msg.set(None);
                                                success_msg.set(None);
                                            },
                                            "{d.label()}"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                WalletAmountInput {
                    asset: AmountAsset::BtcSats,
                    amount_native: amount_sats,
                    max_native: max_for_source,
                    label: "Amount to Move".to_string(),
                    disabled: *preparing.read() || *executing.read(),
                }

                if let Some(ref warn) = *ambiguous_warning.read() {
                    div { class: "rounded-xl border border-amber-500/35 bg-amber-500/10 p-3 text-xs text-amber-700 dark:text-amber-300 space-y-2",
                        div { class: "flex items-center gap-1.5 font-semibold",
                            AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                            "Move Status Unconfirmed — Retry Locked"
                        }
                        p { "{warn}" }
                        button {
                            r#type: "button",
                            class: "px-2.5 py-1 rounded-lg border border-amber-500/40 hover:bg-amber-500/20 font-medium cursor-pointer",
                            onclick: move |_| ambiguous_warning.set(None),
                            "I Checked Both Wallets — Unlock"
                        }
                    }
                }

                if let Some(ref err) = *error_msg.read() {
                    div { class: "rounded-xl border border-destructive/35 bg-destructive/10 p-3 text-xs text-destructive",
                        "{err}"
                    }
                }
                if let Some(ref ok) = *success_msg.read() {
                    div { class: "rounded-xl border border-emerald-500/35 bg-emerald-500/10 p-3 text-xs text-emerald-700 dark:text-emerald-300 flex items-center gap-2",
                        CheckCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                        "{ok}"
                    }
                }

                button {
                    r#type: "button",
                    disabled: *preparing.read()
                        || *executing.read()
                        || same_wallet
                        || cur_src.is_none()
                        || cur_dst.is_none()
                        || amount_sats.read().is_none()
                        || ambiguous_warning.read().is_some(),
                    class: "w-full sm:w-auto px-5 py-2.5 rounded-xl bg-primary text-primary-foreground text-sm font-semibold hover:bg-primary/90 transition cursor-pointer disabled:opacity-50",
                    onclick: move |_| {
                        let (Some(src), Some(dst), Some(sats)) = (*source.peek(), *dest.peek(), *amount_sats.peek()) else {
                            return;
                        };
                        if dst.matches_source(src) {
                            error_msg.set(Some("Choose a different source and destination wallet.".to_string()));
                            return;
                        }
                        preparing.set(true);
                        error_msg.set(None);
                        success_msg.set(None);
                        spawn(async move {
                            let memo = Some(format!("Internal move: {} -> {}", src.label(), dst.label()));
                            let created: Result<(String, Option<(String, String)>), String> = match dst {
                                #[cfg(feature = "spark")]
                                BtcDest::Spark => crate::stores::spark::create_bolt11_invoice(
                                    Some(sats),
                                    memo,
                                    Some(600),
                                )
                                .await
                                .map(|inv| (inv, None)),
                                #[cfg(feature = "cashu")]
                                BtcDest::Cashu => {
                                    let mint_opt = crate::stores::cashu::get_mints().into_iter().next();
                                    match mint_opt {
                                        Some(mint_url) => crate::stores::cashu::create_mint_quote(
                                            mint_url.clone(),
                                            sats,
                                            memo,
                                        )
                                        .await
                                        .map(|q| (q.invoice, Some((mint_url, q.quote_id)))),
                                        None => Err("Add a Cashu mint before moving funds to Cashu.".to_string()),
                                    }
                                }
                                BtcDest::Nwc => nwc_store::make_invoice(
                                    sats.saturating_mul(1000),
                                    memo,
                                    Some(600),
                                )
                                .await
                                .map(|r| (r.invoice, None)),
                            };

                            match created {
                                Ok((bolt11, cashu_quote)) => {
                                    let exp = match InvoiceExpectation::for_sats(sats) {
                                        Ok(e) => e,
                                        Err(e) => {
                                            error_msg.set(Some(e));
                                            preparing.set(false);
                                            return;
                                        }
                                    };
                                    if let Err(e) = validate_invoice(&bolt11, exp) {
                                        error_msg.set(Some(format!("Destination invoice failed validation: {e}")));
                                        preparing.set(false);
                                        return;
                                    }
                                    let mut warnings = vec![];
                                    #[cfg(feature = "cashu")]
                                    if matches!(dst, BtcDest::Cashu) {
                                        warnings.push("Your Cashu deposit quote has been persisted safely. If interrupted mid-transfer, proofs will auto-claim on next sync.".to_string());
                                    }
                                    #[cfg(not(feature = "cashu"))]
                                    let _ = cashu_quote;

                                    prepared.set(Some(PreparedMove {
                                        source: src,
                                        dest: dst,
                                        sats,
                                        bolt11,
                                        #[cfg(feature = "cashu")]
                                        cashu_dest_quote: cashu_quote,
                                    }));
                                    review_details.set(Some(PreSendReviewDetails {
                                        title: "Confirm Internal Bitcoin Move".to_string(),
                                        recipient_label: dst.label().to_string(),
                                        recipient_pubkey: None,
                                        rail_label: format!("{} → {}", src.label(), dst.label()),
                                        amount_display: format_sats_exact(sats),
                                        fiat_display: format_btc_fiat_reactive(sats),
                                        fee_display: Some("Lightning routing fee applies".to_string()),
                                        total_display: format_sats_exact(sats),
                                        memo: Some("Internal self-transfer".to_string()),
                                        warnings,
                                        confirm_label: format!("Move {}", format_sats_exact(sats)),
                                    }));
                                    review_open.set(true);
                                }
                                Err(e) => error_msg.set(Some(e)),
                            }
                            preparing.set(false);
                        });
                    },
                    if *preparing.read() { "Preparing Invoice…" } else { "Review Move" }
                }
            }

            PreSendReviewModal {
                open: review_open,
                details: review_details.read().clone(),
                submitting: *executing.read(),
                on_close: move |_| {
                    if !*executing.peek() {
                        review_open.set(false);
                    }
                },
                on_confirm: move |_| {
                    if *executing.peek() {
                        return;
                    }
                    let Some(mv) = prepared.peek().clone() else {
                        return;
                    };
                    executing.set(true);
                    error_msg.set(None);
                    success_msg.set(None);
                    spawn(async move {
                        let target = PaymentTarget {
                            asset: PaymentAsset::BtcSats,
                            amount_sats: mv.sats,
                            bolt11: Some(mv.bolt11.clone()),
                            ..Default::default()
                        };
                        match coordinator::pay_via_rail(mv.source.rail_id(), &target, None).await {
                            CoordinatorPayOutcome::Paid { .. } => {
                                // If destination is Cashu, claim minted proofs right away and
                                // surface any mint/poll failure explicitly instead of reporting
                                // a misleading green success banner.
                                #[cfg_attr(not(feature = "cashu"), allow(unused_mut))]
                                let mut cashu_claim_err: Option<String> = None;
                                #[cfg(feature = "cashu")]
                                if let Some((mint_url, quote_id)) = mv.cashu_dest_quote {
                                    let mut minted_ok = false;
                                    let mut last_err: Option<String> = None;
                                    for attempt in 0..10u8 {
                                        match crate::stores::cashu::check_mint_quote_status(
                                            mint_url.clone(),
                                            quote_id.clone(),
                                        )
                                        .await
                                        {
                                            Ok(crate::stores::cashu::MintQuoteState::Issued) => {
                                                minted_ok = true;
                                                break;
                                            }
                                            Ok(crate::stores::cashu::MintQuoteState::Paid) => {
                                                match crate::stores::cashu::mint_tokens_from_quote(
                                                    mint_url.clone(),
                                                    quote_id.clone(),
                                                )
                                                .await
                                                {
                                                    Ok(_) => {
                                                        minted_ok = true;
                                                        break;
                                                    }
                                                    Err(e) => {
                                                        last_err = Some(format!(
                                                            "Failed to mint Cashu proofs: {e}"
                                                        ));
                                                        break;
                                                    }
                                                }
                                            }
                                            Ok(_) => {}
                                            Err(e) => {
                                                last_err = Some(format!(
                                                    "Failed to check Cashu mint quote status: {e}"
                                                ));
                                            }
                                        }
                                        if attempt < 9 {
                                            crate::platform::timer::sleep_ms(1200).await;
                                        }
                                    }
                                    if !minted_ok {
                                        cashu_claim_err = Some(match last_err {
                                            Some(detail) => format!(
                                                "Lightning payment from {} succeeded, but claiming Cashu eCash failed ({detail}). Your paid quote ({quote_id}) is saved — retry pending mint quotes in Cashu Settings.",
                                                mv.source.label()
                                            ),
                                            None => format!(
                                                "Lightning payment from {} succeeded, but the Cashu mint has not yet marked quote {quote_id} as paid. Check Cashu pending mint quotes shortly to finish claiming.",
                                                mv.source.label()
                                            ),
                                        });
                                    }
                                }
                                #[cfg(feature = "spark")]
                                if matches!(mv.dest, BtcDest::Spark) {
                                    let _ = crate::stores::spark::sync_wallet().await;
                                }
                                if matches!(mv.dest, BtcDest::Nwc) {
                                    let _ = nwc_store::refresh_balance().await;
                                }
                                if let Some(claim_err) = cashu_claim_err {
                                    error_msg.set(Some(claim_err));
                                } else {
                                    success_msg.set(Some(format!(
                                        "Moved {} from {} to {}!",
                                        format_sats_exact(mv.sats),
                                        mv.source.label(),
                                        mv.dest.label()
                                    )));
                                }
                                prepared.set(None);
                                review_open.set(false);
                            }
                            CoordinatorPayOutcome::Ambiguous { reason, .. } => {
                                ambiguous_warning.set(Some(reason));
                                review_open.set(false);
                            }
                            CoordinatorPayOutcome::Failed { reason, .. } => {
                                error_msg.set(Some(reason));
                                review_open.set(false);
                            }
                        }
                        executing.set(false);
                    });
                },
            }
            }
        }
    }
}

#[cfg(feature = "btc")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SweepFeeTier {
    Slow,
    #[default]
    Normal,
    Fast,
}

/// 1-click L1 sweep card transferring incoming NIP-BC Taproot (`bc1p…`) on-chain zaps
/// into a fresh Funding Key BIP-84 Native SegWit (`bc1q…`) receive address.
#[cfg(feature = "btc")]
#[component]
fn NipBcToFundingSweepCard() -> Element {
    use crate::stores::btc::{
        self, BtcOnChainStoreStateStoreExt, WireSendPlanPreview, BTC_ONCHAIN_WALLET,
        CAP_EXTERNAL_NIP55, CAP_LOCAL_KEY,
    };

    let hide_balances = is_balance_hidden();
    let display_currency = active_fiat_currency_reactive();
    let terms_accepted = btc::terms_accepted_reactive();
    let st = BTC_ONCHAIN_WALLET.resolve();
    let initialized = *st.initialized().read();
    let funding_ready = *st.funding_key_ready().read();
    let nipbc_total = st
        .nipbc_confirmed_sats()
        .read()
        .saturating_add(*st.nipbc_unconfirmed_sats().read());
    let funding_addr = st.funding_receive_address().read().clone();
    let nipbc_cap = st.nipbc_signer_capability().read().clone();
    let fee_tiers = *st.fee_tiers().read();

    let is_watch_only = nipbc_cap != CAP_LOCAL_KEY && nipbc_cap != CAP_EXTERNAL_NIP55;

    let mut selected_tier = use_signal(|| SweepFeeTier::Normal);
    let mut building = use_signal(|| false);
    let mut executing = use_signal(|| false);
    let mut sweep_preview = use_signal(|| Option::<WireSendPlanPreview>::None);
    let mut review_open = use_signal(|| false);
    let mut review_details = use_signal(|| Option::<PreSendReviewDetails>::None);
    let mut watch_only_psbt = use_signal(|| Option::<String>::None);
    let mut err_msg = use_signal(|| Option::<String>::None);
    let mut ok_msg = use_signal(|| Option::<String>::None);

    let chosen_rate = match *selected_tier.read() {
        SweepFeeTier::Slow => fee_tiers.slow_sat_vb,
        SweepFeeTier::Normal => fee_tiers.normal_sat_vb,
        SweepFeeTier::Fast => fee_tiers.fast_sat_vb,
    };

    rsx! {
        div { class: "rounded-2xl border border-border bg-card p-5 space-y-4 shadow-xs",
            div { class: "flex flex-wrap items-start justify-between gap-3",
                div { class: "flex items-start gap-3 min-w-0",
                    div { class: "w-9 h-9 rounded-full bg-orange-500/12 text-orange-600 dark:text-orange-400 flex items-center justify-center shrink-0",
                        BitcoinIcon { class: "w-4 h-4".to_string() }
                    }
                    div { class: "space-y-1 min-w-0",
                        div { class: "flex flex-wrap items-center gap-2",
                            h3 { class: "text-base font-bold text-foreground",
                                "NIP-BC Taproot → Funding Key SegWit"
                            }
                            span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-orange-500/12 text-orange-700 dark:text-orange-300 text-[10px] font-semibold",
                                ZapIcon { class: "w-3 h-3".to_string() }
                                "On-Chain L1 Sweep"
                            }
                        }
                        p { class: "text-xs text-muted-foreground leading-relaxed",
                            "Consolidate incoming NIP-BC Taproot (bc1p…) zaps into a fresh Funding Key Native SegWit (bc1q…) address with 1-click preview and FEE_ABOVE_PREVIEW protection."
                        }
                    }
                }
                div { class: "text-end shrink-0",
                    div { class: "text-[11px] text-muted-foreground", "NIP-BC Balance" }
                    div { class: "font-mono text-sm font-bold tabular-nums text-foreground",
                        if hide_balances {
                            "••••"
                        } else {
                            "{format_sats_exact(nipbc_total)}"
                        }
                    }
                }
            }

            if !terms_accepted {
                div { class: "rounded-xl border border-dashed border-border bg-muted/30 p-4 text-xs text-muted-foreground",
                    "Activate On-Chain Bitcoin in the On-Chain tab first to scan your NIP-BC Taproot address and sweep incoming zaps to Funding Key SegWit."
                }
            } else if !initialized {
                div { class: "rounded-xl border border-dashed border-border bg-muted/30 p-4 flex flex-wrap items-center justify-between gap-2 text-xs text-muted-foreground",
                    span { "Sync your On-Chain Bitcoin wallet to check for sweepable NIP-BC UTXOs." }
                    button {
                        r#type: "button",
                        class: "px-3 py-1.5 rounded-lg border border-border bg-background hover:bg-accent text-foreground font-semibold cursor-pointer",
                        onclick: move |_| {
                            err_msg.set(None);
                            spawn(async move {
                                if let Err(e) = btc::sync_wallet().await {
                                    err_msg.set(Some(e));
                                }
                            });
                        },
                        "Sync Now"
                    }
                }
            } else if !funding_ready {
                div { class: "rounded-xl border border-amber-500/35 bg-amber-500/10 p-3.5 text-xs text-amber-800 dark:text-amber-200",
                    "Set up your 24-word Funding Key first so there is a BIP-84 Native SegWit (bc1q…) destination address to sweep into."
                }
            } else if nipbc_total == 0 {
                div { class: "rounded-xl border border-dashed border-border bg-muted/30 p-4 text-xs text-muted-foreground",
                    "No spendable sats waiting in NIP-BC Taproot right now. Incoming on-chain NIP-BC zaps (kind:8333) will appear here ready for 1-click sweep."
                }
            } else {
                div { class: "space-y-3",
                    if let Some(ref dest_addr) = funding_addr {
                        div { class: "rounded-xl border border-border bg-muted/30 px-3.5 py-2.5 flex flex-wrap items-center justify-between gap-2 text-xs",
                            span { class: "text-muted-foreground", "Destination (Fresh SegWit)" }
                            span { class: "font-mono text-foreground",
                                "{truncate_middle(dest_addr, 16, 10)}"
                            }
                        }
                    }

                    div { class: "flex flex-wrap items-center gap-2 text-xs",
                        span { class: "text-muted-foreground", "Fee tier:" }
                        for (tier, lbl, rate) in [
                            (SweepFeeTier::Slow, "Slow", fee_tiers.slow_sat_vb),
                            (SweepFeeTier::Normal, "Normal", fee_tiers.normal_sat_vb),
                            (SweepFeeTier::Fast, "Fast", fee_tiers.fast_sat_vb),
                        ] {
                            {
                                let active = *selected_tier.read() == tier;
                                rsx! {
                                    button {
                                        key: "sweep-tier-{lbl}",
                                        r#type: "button",
                                        class: if active {
                                            "px-2.5 py-1 rounded-full bg-orange-500/15 text-orange-700 dark:text-orange-300 border border-orange-500/35 font-semibold cursor-pointer"
                                        } else {
                                            "px-2.5 py-1 rounded-full border border-border bg-background hover:bg-accent text-muted-foreground hover:text-foreground cursor-pointer"
                                        },
                                        onclick: move |_| selected_tier.set(tier),
                                        "{lbl} ({rate:.1} sat/vB)"
                                    }
                                }
                            }
                        }
                    }

                    div { class: "flex flex-wrap items-center justify-between gap-2",
                        div { class: "inline-flex items-center gap-1.5 text-[11px] text-muted-foreground",
                            ShieldIcon { class: "w-3.5 h-3.5 text-emerald-500".to_string() }
                            if nipbc_cap == CAP_LOCAL_KEY {
                                "Signs locally with Nostr key (BIP-341 Schnorr)"
                            } else if nipbc_cap == CAP_EXTERNAL_NIP55 {
                                "Signs via external NIP-55 Android signer"
                            } else {
                                "Watch-only signer: exports unsigned BIP-174 PSBT"
                            }
                        }

                        button {
                            r#type: "button",
                            disabled: *building.read() || *executing.read(),
                            class: "px-4 py-2 rounded-xl bg-orange-500 hover:bg-orange-600 text-white text-xs font-semibold transition cursor-pointer disabled:opacity-50",
                            onclick: move |_| {
                                building.set(true);
                                err_msg.set(None);
                                ok_msg.set(None);
                                watch_only_psbt.set(None);
                                let currency = display_currency.clone();
                                spawn(async move {
                                    match btc::preview_sweep_nipbc_to_funding(chosen_rate).await {
                                        Ok(prev) => {
                                            if is_watch_only {
                                                watch_only_psbt
                                                    .set(Some(prev.unsigned_psbt_base64.clone()));
                                            } else {
                                                let dest_display = prev
                                                    .resolved_outputs
                                                    .first()
                                                    .map(|o| truncate_middle(&o.resolved_address, 16, 10))
                                                    .unwrap_or_else(|| "Funding Key SegWit (bc1q…)".to_string());
                                                let fiat_display = crate::services::payments::btc_price::sats_to_fiat(
                                                    prev.recipient_total_sats,
                                                    &currency,
                                                )
                                                .map(|v| format_market_price_compact(v, &currency));
                                                let warnings = vec![format!(
                                                    "Protected by FEE_ABOVE_PREVIEW: signing aborts if fee exceeds {} ({} vB @ {:.2} sat/vB).",
                                                    format_sats_exact(prev.fee_sats),
                                                    prev.vbytes,
                                                    prev.effective_fee_rate,
                                                )];
                                                review_details.set(Some(PreSendReviewDetails {
                                                    title: "Confirm NIP-BC → Funding Key Sweep".to_string(),
                                                    recipient_label: dest_display,
                                                    recipient_pubkey: None,
                                                    rail_label: "NIP-BC Taproot → Funding Key SegWit".to_string(),
                                                    amount_display: format_sats_exact(prev.recipient_total_sats),
                                                    fiat_display,
                                                    fee_display: Some(format!(
                                                        "{} ({} vB @ {:.1} sat/vB)",
                                                        format_sats_exact(prev.fee_sats),
                                                        prev.vbytes,
                                                        prev.effective_fee_rate
                                                    )),
                                                    total_display: format_sats_exact(prev.total_input_sats),
                                                    memo: Some(format!(
                                                        "Sweeps {} UTXO(s) with BIP-125 RBF enabled",
                                                        prev.selected_inputs.len()
                                                    )),
                                                    warnings,
                                                    confirm_label: format!(
                                                        "Sweep {}",
                                                        format_sats_exact(prev.recipient_total_sats)
                                                    ),
                                                }));
                                                sweep_preview.set(Some(prev));
                                                review_open.set(true);
                                            }
                                        }
                                        Err(e) => err_msg.set(Some(e)),
                                    }
                                    building.set(false);
                                });
                            },
                            if *building.read() {
                                "Preparing Sweep…"
                            } else if is_watch_only {
                                "Build Unsigned Sweep PSBT"
                            } else {
                                "Sweep NIP-BC → SegWit"
                            }
                        }
                    }

                    if let Some(ref psbt_b64) = *watch_only_psbt.read() {
                        div { class: "rounded-xl border border-amber-500/35 bg-amber-500/10 p-3 space-y-2 text-xs",
                            div { class: "flex items-center justify-between gap-2",
                                span { class: "font-semibold text-amber-800 dark:text-amber-200",
                                    "Unsigned Sweep PSBT Ready (Watch-Only)"
                                }
                                CopyButton {
                                    value: psbt_b64.clone(),
                                    label: Some("Copy PSBT".to_string()),
                                }
                            }
                            p { class: "text-[11px] text-amber-800 dark:text-amber-200",
                                "Sign this PSBT externally, then paste the signed PSBT in the On-Chain → Send tab to broadcast."
                            }
                        }
                    }
                }
            }

            if let Some(ref err) = *err_msg.read() {
                div { class: "rounded-xl border border-destructive/35 bg-destructive/10 p-3 text-xs text-destructive",
                    "{err}"
                }
            }
            if let Some(ref ok) = *ok_msg.read() {
                div { class: "rounded-xl border border-emerald-500/35 bg-emerald-500/10 p-3 text-xs text-emerald-700 dark:text-emerald-300 flex items-center gap-2",
                    CheckCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                    span { class: "break-all", "{ok}" }
                }
            }

            PreSendReviewModal {
                open: review_open,
                details: review_details.read().clone(),
                submitting: *executing.read(),
                on_close: move |_| {
                    if !*executing.peek() {
                        review_open.set(false);
                    }
                },
                on_confirm: move |_| {
                    if *executing.peek() {
                        return;
                    }
                    let Some(prev) = sweep_preview.peek().clone() else {
                        return;
                    };
                    executing.set(true);
                    err_msg.set(None);
                    ok_msg.set(None);
                    spawn(async move {
                        match btc::execute_sweep_nipbc_to_funding(prev).await {
                            Ok(res) => {
                                review_open.set(false);
                                sweep_preview.set(None);
                                ok_msg.set(Some(if res.ambiguous {
                                    format!(
                                        "Sweep broadcast ambiguous for {}. Spend locks remain held until reconciled.",
                                        res.txid
                                    )
                                } else {
                                    format!(
                                        "Swept {} to Funding Key SegWit! TxID: {}",
                                        format_sats_exact(res.recipient_total_sats),
                                        res.txid
                                    )
                                }));
                            }
                            Err(e) => {
                                review_open.set(false);
                                err_msg.set(Some(e));
                            }
                        }
                        executing.set(false);
                    });
                },
            }
        }
    }
}
