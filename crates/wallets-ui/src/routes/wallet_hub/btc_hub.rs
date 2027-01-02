//! Grouped Bitcoin (`BTC`) hub inside `/wallet?asset=btc`.
//!
//! Unifies all Bitcoin transfer rails under one currency:
//! - **Overview**: total BTC balance + unified Send (contact picker + `noffer1…`
//!   / BOLT11 / BIP-321) + unified Receive QR with beneath-QR transfer-type
//!   switcher + clickable provider cards (`Spark`, `Cashu`, `NWC`, `CLINK`)
//! - **Spark** (`SparkWalletWorkspace`)
//! - **Cashu** (`CashuWalletWorkspace`)
//! - **NWC** (`NwcWalletWorkspace`)
//! - **CLINK** (`ClinkDebitWorkspace`)
//! - **Move** (`BitcoinMovePanel`)

use dioxus::prelude::*;
#[cfg(feature = "cashu")]
use nostrblue_protocol::cashu_types::{
    cashu_unit_sort_key, format_cashu_amount, format_cashu_amount_short,
};
use nostrblue_protocol::clink::{ClinkPointer, ClinkPointerParser};
use nostrblue_protocol::nip99_commerce::format_sats_exact;
use nostrblue_protocol::spark_uri::ParsedSparkInput;
use nostrblue_protocol::wallet_keys::{rail_ids, PaymentAssetKind};
use nostrblue_protocol::wallet_uri::{
    classify_universal_input, ParsedCashuInput, ParsedLightningInput, UniversalWalletInput,
};
#[cfg(feature = "cashu")]
use nostrblue_protocol::CompactSortExt;

use super::move_panel::BitcoinMovePanel;
#[cfg(feature = "btc")]
use crate::components::btc::{BtcOnChainPrefillAction, BtcOnChainWorkspace};
#[cfg(feature = "cashu")]
use crate::components::cashu::{CashuPrefillAction, CashuWalletWorkspace};
use crate::components::clink::{ClinkDebitWorkspace, ClinkOfferPaySheet, ClinkPrefillAction};
use crate::components::icons::{
    ArrowsExchangeIcon, BitcoinIcon, BoltIcon, ChevronRightIcon, DownloadIcon, LinkIcon,
    QrCodeIcon, SendIcon, WalletIcon,
};
use crate::components::nwc::{NwcPrefillAction, NwcWalletWorkspace};
#[cfg(feature = "spark")]
use crate::components::spark::{SparkPrefillAction, SparkWalletWorkspace};
use crate::components::wallet_shared::{
    format_btc_fiat_reactive, is_balance_hidden, truncate_middle, WalletContactCandidate,
    WalletContactPicker,
};
use crate::components::{CopyButton, QrCodeSvg};
use crate::stores::ui::i18n::tr;
use crate::stores::ui::settings_store::SETTINGS;
use crate::stores::wallet_balance_cache::{CachedWalletBalancesStoreExt, CACHED_WALLET_BALANCES};
use crate::stores::{auth_store, clink_store, nwc_store, profiles};

/// Sub-view inside [`BitcoinHub`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BitcoinSubWallet {
    #[default]
    Overview,
    #[cfg(feature = "btc")]
    OnChain,
    #[cfg(feature = "spark")]
    Spark,
    #[cfg(feature = "cashu")]
    Cashu,
    Nwc,
    Clink,
    Move,
}

impl BitcoinSubWallet {
    pub fn from_param(wallet: Option<&str>) -> Self {
        match wallet.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            #[cfg(feature = "btc")]
            Some("onchain") | Some("l1") | Some("btc_l1") => Self::OnChain,
            #[cfg(feature = "spark")]
            Some("spark") => Self::Spark,
            #[cfg(feature = "cashu")]
            Some("cashu") | Some("ecash") => Self::Cashu,
            Some("nwc") => Self::Nwc,
            Some("clink") => Self::Clink,
            Some("move") | Some("transfer") => Self::Move,
            _ => Self::Overview,
        }
    }

    pub fn as_param(self) -> Option<&'static str> {
        match self {
            Self::Overview => None,
            #[cfg(feature = "btc")]
            Self::OnChain => Some("onchain"),
            #[cfg(feature = "spark")]
            Self::Spark => Some("spark"),
            #[cfg(feature = "cashu")]
            Self::Cashu => Some("cashu"),
            Self::Nwc => Some("nwc"),
            Self::Clink => Some("clink"),
            Self::Move => Some("move"),
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Overview => "All BTC",
            #[cfg(feature = "btc")]
            Self::OnChain => "On-Chain",
            #[cfg(feature = "spark")]
            Self::Spark => "Spark",
            #[cfg(feature = "cashu")]
            Self::Cashu => "Cashu",
            Self::Nwc => "NWC",
            Self::Clink => "CLINK",
            Self::Move => "Move",
        }
    }

    pub fn display_label(self) -> String {
        match self {
            Self::Overview => tr("wallets.overview"),
            #[cfg(feature = "btc")]
            Self::OnChain => tr("wallets.onchain"),
            #[cfg(feature = "spark")]
            Self::Spark => tr("nav.spark_wallet"),
            #[cfg(feature = "cashu")]
            Self::Cashu => tr("nav.cashu"),
            Self::Nwc => "NWC".to_string(),
            Self::Clink => "CLINK".to_string(),
            Self::Move => "Move".to_string(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReceiveTransferType {
    #[cfg(feature = "btc")]
    OnChainBitcoin,
    #[cfg(feature = "spark")]
    SparkAddress,
    #[cfg(feature = "cashu")]
    CashuLightning,
    NwcInvoice,
    ClinkOffer,
}

/// Per-provider prefill signal channels passed from `/wallet` into [`BitcoinHub`].
#[derive(Clone, Copy, PartialEq)]
pub struct BitcoinPrefillChannels {
    #[cfg(feature = "btc")]
    pub onchain: Signal<Option<BtcOnChainPrefillAction>>,
    #[cfg(feature = "spark")]
    pub spark: Signal<Option<SparkPrefillAction>>,
    #[cfg(feature = "cashu")]
    pub cashu: Signal<Option<CashuPrefillAction>>,
    pub nwc: Signal<Option<NwcPrefillAction>>,
    pub clink: Signal<Option<ClinkPrefillAction>>,
}

#[component]
pub fn BitcoinHub(
    sub_wallet: BitcoinSubWallet,
    #[props(default)]
    tab: Option<String>,
    on_select_sub: EventHandler<BitcoinSubWallet>,
    on_tab_change: EventHandler<Option<String>>,
    on_open_qr: EventHandler<()>,
    prefills: BitcoinPrefillChannels,
) -> Element {
    #[cfg(feature = "btc")]
    let onchain_prefill = prefills.onchain;
    #[cfg(feature = "spark")]
    let spark_prefill = prefills.spark;
    #[cfg(feature = "cashu")]
    let cashu_prefill = prefills.cashu;
    let nwc_prefill = prefills.nwc;
    let clink_prefill = prefills.clink;
    let hide_balances = is_balance_hidden();
    let cached = CACHED_WALLET_BALANCES.resolve();

    // Unified BTC balance across balance-bearing providers (live with frame-0 cache fallback).
    #[cfg(feature = "spark")]
    let (spark_ready, spark_sats, spark_ln_addr, spark_addr) = {
        use crate::stores::spark::{SparkWalletStatus, SparkWalletStoreStoreExt, SPARK_WALLET};
        let st = SPARK_WALLET.resolve();
        let ready = *st.status().read() == SparkWalletStatus::Ready;
        let sats = if ready {
            *st.balance_sats().read()
        } else {
            cached.spark_sats().read().unwrap_or(0)
        };
        let ln_addr = st
            .lightning_address()
            .read()
            .as_ref()
            .map(|a| a.lightning_address.clone());
        let addr = st.spark_address().read().clone();
        (ready, sats, ln_addr, addr)
    };
    #[cfg(not(feature = "spark"))]
    let spark_sats = 0u64;

    #[cfg(feature = "cashu")]
    let (cashu_ready, cashu_loading, cashu_sats, cashu_other_units): (
        bool,
        bool,
        u64,
        Vec<(String, u64)>,
    ) = {
        let status = crate::stores::cashu::WALLET_STATUS.read().clone();
        let has_live = matches!(
            status,
            crate::stores::cashu::WalletStatus::Ready
                | crate::stores::cashu::WalletStatus::Recovering
        );
        let loading = matches!(
            status,
            crate::stores::cashu::WalletStatus::Loading
                | crate::stores::cashu::WalletStatus::Recovering
        );
        if has_live {
            let live = crate::stores::cashu_cdk_bridge::WALLET_BALANCES.read();
            let other: Vec<(String, u64)> = live
                .non_sat_units()
                .filter(|b| b.available > 0)
                .map(|b| (b.unit.clone(), b.available))
                .collect();
            (has_live, loading, live.available, other)
        } else {
            let sats = cached.cashu_sats().read().unwrap_or(0);
            let mut other: Vec<(String, u64)> = cached
                .cashu_other_units()
                .read()
                .iter()
                .filter(|(u, amt)| u.as_str() != "sat" && **amt > 0)
                .map(|(u, amt)| (u.clone(), *amt))
                .collect();
            other.sort_compact_by(|a, b| {
                cashu_unit_sort_key(&a.0)
                    .cmp(&cashu_unit_sort_key(&b.0))
                    .then_with(|| a.0.cmp(&b.0))
            });
            (has_live, loading, sats, other)
        }
    };
    #[cfg(not(feature = "cashu"))]
    let cashu_sats = 0u64;

    let nwc_connected = nwc_store::is_connected();
    let nwc_sats = if nwc_connected {
        (*nwc_store::NWC_BALANCE.read())
            .map(|m| m / 1000)
            .or(*cached.nwc_sats().read())
            .unwrap_or(0)
    } else {
        0
    };
    let nwc_alias = nwc_store::NWC_INFO
        .read()
        .as_ref()
        .and_then(|i| i.alias.clone())
        .unwrap_or_else(|| "NWC Wallet".to_string());

    #[cfg(feature = "btc")]
    let (
        btc_onchain_ready,
        btc_onchain_syncing,
        btc_onchain_nipbc_sats,
        btc_onchain_sats,
        btc_onchain_mode,
        btc_funding_addr,
        btc_nipbc_addr,
    ) = {
        use crate::stores::btc::{BtcOnChainStoreStateStoreExt, BTC_ONCHAIN_WALLET};
        use nostrblue_core::stores::ui::settings_store::{AppSettingsStoreExt, SETTINGS};
        let st = BTC_ONCHAIN_WALLET.resolve();
        let ready = *st.initialized().read();
        let syncing = *st.syncing().read();
        let mode = if ready {
            *st.mode().read()
        } else {
            SETTINGS.resolve().payments().read().onchain_btc_wallet_mode
        };
        let funding_sats = if ready {
            st.funding_confirmed_sats()
                .read()
                .saturating_add(*st.funding_unconfirmed_sats().read())
        } else {
            cached.btc_onchain_funding_sats().read().unwrap_or(0)
        };
        let nipbc_sats = if ready {
            st.nipbc_confirmed_sats()
                .read()
                .saturating_add(*st.nipbc_unconfirmed_sats().read())
        } else {
            cached.btc_onchain_nipbc_sats().read().unwrap_or(0)
        };
        let total = funding_sats.saturating_add(nipbc_sats);
        let f_addr = st.funding_receive_address().read().clone();
        let n_addr = st.nipbc_address().read().clone();
        (ready, syncing, nipbc_sats, total, mode, f_addr, n_addr)
    };
    #[cfg(not(feature = "btc"))]
    let btc_onchain_sats = 0u64;

    let clink_active = clink_store::active_debit_entry_tracked();
    let total_btc_sats = spark_sats
        .saturating_add(cashu_sats)
        .saturating_add(nwc_sats)
        .saturating_add(btc_onchain_sats);
    let total_btc_fiat = format_btc_fiat_reactive(total_btc_sats);

    // Quick Send & Receive state on Overview
    let mut quick_send_input = use_signal(String::new);
    let mut quick_send_err = use_signal(|| Option::<String>::None);
    let mut offer_sheet_open = use_signal(|| false);
    let mut offer_sheet_bech32 = use_signal(String::new);
    let mut offer_sheet_recipient = use_signal(|| Option::<String>::None);

    let default_recv = {
        #[cfg(feature = "spark")]
        {
            ReceiveTransferType::SparkAddress
        }
        #[cfg(all(not(feature = "spark"), feature = "btc"))]
        {
            ReceiveTransferType::OnChainBitcoin
        }
        #[cfg(all(not(feature = "spark"), not(feature = "btc"), feature = "cashu"))]
        {
            ReceiveTransferType::CashuLightning
        }
        #[cfg(all(not(feature = "spark"), not(feature = "btc"), not(feature = "cashu")))]
        {
            ReceiveTransferType::NwcInvoice
        }
    };
    let mut receive_type = use_signal(move || default_recv);
    let my_clink_offer = auth_store::get_pubkey()
        .and_then(|pk| profiles::get_cached_profile(&pk))
        .and_then(|p| p.clink_offer);

    let sub_tabs: Vec<BitcoinSubWallet> = {
        let mut t = vec![BitcoinSubWallet::Overview];
        #[cfg(feature = "btc")]
        t.push(BitcoinSubWallet::OnChain);
        #[cfg(feature = "spark")]
        t.push(BitcoinSubWallet::Spark);
        #[cfg(feature = "cashu")]
        t.push(BitcoinSubWallet::Cashu);
        t.push(BitcoinSubWallet::Nwc);
        t.push(BitcoinSubWallet::Clink);
        t.push(BitcoinSubWallet::Move);
        t
    };

    let has_clink_active = clink_active.is_some();
    let route_btc_destination = use_callback(move |raw: String| {
        let trimmed = raw.trim().to_string();
        quick_send_err.set(None);
        if trimmed.is_empty() {
            return;
        }
        if ClinkPointerParser::parse_offer(&trimmed).is_some() {
            offer_sheet_bech32.set(trimmed);
            offer_sheet_recipient.set(None);
            offer_sheet_open.set(true);
            return;
        }
        #[cfg(feature = "btc")]
        if crate::stores::btc::is_valid_mainnet_silent_payment_address(&trimmed) {
            let mut op = onchain_prefill;
            op.set(Some(BtcOnChainPrefillAction::Send {
                target: trimmed,
                amount_sats: None,
            }));
            on_select_sub.call(BitcoinSubWallet::OnChain);
            return;
        }
        let Ok(classified) = classify_universal_input(&trimmed) else {
            #[cfg(feature = "btc")]
            if let Ok(parsed_btc) = crate::stores::btc::parse_btc_onchain_send_input(&trimmed) {
                let mut op = onchain_prefill;
                op.set(Some(BtcOnChainPrefillAction::Send {
                    target: parsed_btc.address,
                    amount_sats: parsed_btc.amount_sats,
                }));
                on_select_sub.call(BitcoinSubWallet::OnChain);
                return;
            }
            quick_send_err.set(Some(
                "Enter a valid BOLT11 invoice, BOLT12 offer, Lightning Address, CLINK noffer1…, BIP-321 URI, Silent Payment sp1…, or Cashu token.".to_string(),
            ));
            return;
        };
        let avail = BtcRouteAvailability {
            btc_onchain_enabled: cfg!(feature = "btc"),
            #[cfg(feature = "btc")]
            btc_onchain_ready,
            #[cfg(not(feature = "btc"))]
            btc_onchain_ready: false,
            spark_enabled: cfg!(feature = "spark"),
            #[cfg(feature = "spark")]
            spark_ready,
            #[cfg(not(feature = "spark"))]
            spark_ready: false,
            nwc_connected,
            cashu_enabled: cfg!(feature = "cashu"),
            #[cfg(feature = "cashu")]
            cashu_ready,
            #[cfg(not(feature = "cashu"))]
            cashu_ready: false,
            clink_active: has_clink_active,
        };
        let ordered_rails = current_btc_spend_priority_rails();
        match plan_btc_destination_route(classified, avail, &ordered_rails) {
            BtcDestinationRoute::BtcOnChainSend {
                target,
                amount_sats,
            } => {
                #[cfg(feature = "btc")]
                {
                    let mut op = onchain_prefill;
                    op.set(Some(BtcOnChainPrefillAction::Send {
                        target,
                        amount_sats,
                    }));
                    on_select_sub.call(BitcoinSubWallet::OnChain);
                }
                #[cfg(not(feature = "btc"))]
                {
                    let _ = (target, amount_sats);
                    quick_send_err.set(Some(
                        "On-Chain Bitcoin L1 wallet is not enabled in this build.".to_string(),
                    ));
                }
            }
            BtcDestinationRoute::ClinkOffer(encoded) => {
                offer_sheet_bech32.set(encoded);
                offer_sheet_recipient.set(None);
                offer_sheet_open.set(true);
            }
            BtcDestinationRoute::ClinkDebit(encoded) => {
                let mut cp = clink_prefill;
                cp.set(Some(ClinkPrefillAction::ConnectDebit(encoded)));
                on_select_sub.call(BitcoinSubWallet::Clink);
            }
            BtcDestinationRoute::SparkSend(target) => {
                #[cfg(feature = "spark")]
                {
                    let mut sp = spark_prefill;
                    sp.set(Some(SparkPrefillAction::SendTo(Some(target))));
                    on_select_sub.call(BitcoinSubWallet::Spark);
                }
                #[cfg(not(feature = "spark"))]
                {
                    let _ = target;
                    quick_send_err.set(Some(
                        "Enable Spark Lightning to pay this Bitcoin or Lightning destination.".to_string(),
                    ));
                }
            }
            BtcDestinationRoute::NwcPayInvoice(inv) => {
                let mut np = nwc_prefill;
                np.set(Some(NwcPrefillAction::PayInvoice(inv)));
                on_select_sub.call(BitcoinSubWallet::Nwc);
            }
            BtcDestinationRoute::CashuSendLightning(val) => {
                #[cfg(feature = "cashu")]
                {
                    let mut cp = cashu_prefill;
                    cp.set(Some(CashuPrefillAction::SendLightning(val)));
                    on_select_sub.call(BitcoinSubWallet::Cashu);
                }
                #[cfg(not(feature = "cashu"))]
                {
                    let _ = val;
                    quick_send_err.set(Some(
                        "Enable Cashu eCash to pay BOLT12 offers or melt Lightning invoices.".to_string(),
                    ));
                }
            }
            BtcDestinationRoute::ClinkPayInvoice(inv) => {
                let mut cp = clink_prefill;
                cp.set(Some(ClinkPrefillAction::PayInvoice(inv)));
                on_select_sub.call(BitcoinSubWallet::Clink);
            }
            BtcDestinationRoute::CashuClaimToken(tok) => {
                #[cfg(feature = "cashu")]
                {
                    let mut cp = cashu_prefill;
                    cp.set(Some(CashuPrefillAction::ClaimToken(tok)));
                    on_select_sub.call(BitcoinSubWallet::Cashu);
                }
                #[cfg(not(feature = "cashu"))]
                {
                    let _ = tok;
                    quick_send_err.set(Some("Enable Cashu eCash to claim tokens.".to_string()));
                }
            }
            BtcDestinationRoute::CashuPayRequest(req) => {
                #[cfg(feature = "cashu")]
                {
                    let mut cp = cashu_prefill;
                    cp.set(Some(CashuPrefillAction::PayRequest(req)));
                    on_select_sub.call(BitcoinSubWallet::Cashu);
                }
                #[cfg(not(feature = "cashu"))]
                {
                    let _ = req;
                    quick_send_err.set(Some("Enable Cashu eCash to pay Cashu requests.".to_string()));
                }
            }
            BtcDestinationRoute::Error(msg) => {
                quick_send_err.set(Some(msg));
            }
        }
    });

    rsx! {
        div { class: "space-y-5",
            // ── Grouped Bitcoin Summary + Sub-Wallet Switcher ──
            section { class: "rounded-2xl border border-border bg-card p-4 sm:p-5 space-y-4 shadow-xs",
                div { class: "flex flex-wrap items-center justify-between gap-3",
                    div { class: "flex items-center gap-3 min-w-0",
                        div { class: "w-10 h-10 rounded-full bg-orange-500/12 text-orange-600 dark:text-orange-400 flex items-center justify-center shrink-0",
                            BitcoinIcon { class: "w-5 h-5".to_string() }
                        }
                        div { class: "min-w-0",
                            div { class: "text-xs font-medium text-muted-foreground", {format!("{} (BTC)", tr("wallets.bitcoin"))} }
                            div { class: "flex flex-wrap items-baseline gap-2",
                                span { class: "text-xl sm:text-2xl font-bold font-mono tabular-nums text-foreground",
                                    if hide_balances { "••••" } else { "{format_sats_exact(total_btc_sats)}" }
                                }
                                if !hide_balances
                                    && let Some(ref fiat) = total_btc_fiat
                                {
                                    span { class: "text-xs font-semibold text-orange-600 dark:text-orange-400 tabular-nums",
                                        "≈ {fiat}"
                                    }
                                }
                            }
                        }
                    }

                    if let Some(ref debit) = clink_active {
                        span { class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full border border-amber-500/30 bg-amber-500/10 text-amber-700 dark:text-amber-300 text-[11px] font-medium",
                            BoltIcon { class: "w-3 h-3".to_string() }
                            "+ CLINK ({debit.alias}) · Remote balance"
                        }
                    }
                }

                // Bitcoin sub-provider pill switcher
                nav {
                    class: "flex items-center gap-1.5 overflow-x-auto pb-0.5",
                    role: "tablist",
                    aria_label: "Bitcoin transfer providers",
                    for st in sub_tabs {
                        {
                            let selected = sub_wallet == st;
                            rsx! {
                                button {
                                    key: "{st.label()}",
                                    r#type: "button",
                                    role: "tab",
                                    "aria-selected": selected,
                                    class: if selected {
                                        "px-3.5 py-1.5 rounded-full bg-orange-500 text-white text-xs font-semibold transition whitespace-nowrap cursor-pointer"
                                    } else {
                                        "px-3.5 py-1.5 rounded-full border border-border bg-background hover:bg-accent text-xs font-medium text-muted-foreground hover:text-foreground transition whitespace-nowrap cursor-pointer"
                                    },
                                    onclick: move |_| on_select_sub.call(st),
                                    {st.display_label()}
                                }
                            }
                        }
                    }
                }
            }

            // ── Active Sub-Wallet Content ──
            match sub_wallet {
                BitcoinSubWallet::Overview => rsx! {
                    div { class: "space-y-5",
                        // Unified BTC Send + Receive side-by-side on desktop
                        div { class: "grid grid-cols-1 lg:grid-cols-2 gap-4",
                            // Unified BTC Send
                            section { class: "rounded-2xl border border-border bg-card p-5 space-y-4",
                                div { class: "flex items-center justify-between gap-2",
                                    div { class: "flex items-center gap-2",
                                        SendIcon { class: "w-4 h-4 text-orange-500".to_string() }
                                        h3 { class: "text-sm font-bold text-foreground", {format!("{} · {}", tr("wallets.bitcoin"), tr("wallets.send"))} }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full border border-border bg-background hover:bg-accent text-[11px] font-medium text-foreground cursor-pointer",
                                        onclick: move |_| on_open_qr.call(()),
                                        QrCodeIcon { class: "w-3.5 h-3.5".to_string() }
                                        "Scan QR"
                                    }
                                }

                                WalletContactPicker {
                                    require_btc_route: true,
                                    on_select: move |contact: WalletContactCandidate| {
                                        if let Some(offer) = contact.clink_offer {
                                            offer_sheet_bech32.set(offer);
                                            offer_sheet_recipient.set(Some(contact.pubkey));
                                            offer_sheet_open.set(true);
                                        } else if let Some(b12) = contact.bolt12_offer
                                            && cfg!(feature = "cashu")
                                        {
                                            route_btc_destination.call(b12);
                                        } else if let Some(lud16) = contact.lud16 {
                                            route_btc_destination.call(lud16);
                                        } else {
                                            #[cfg(feature = "btc")]
                                            if let Some(nipbc_addr) = contact.nipbc_address {
                                                route_btc_destination.call(nipbc_addr);
                                            }
                                        }
                                    },
                                }

                                div { class: "flex gap-2",
                                    input {
                                        r#type: "text",
                                        aria_label: "Bitcoin invoice, CLINK offer, or Lightning address",
                                        placeholder: "noffer1…, lnbc1…, user@domain, bitcoin:…",
                                        value: "{quick_send_input}",
                                        class: "flex-1 rounded-xl border border-border bg-background px-3 py-2 text-xs font-mono text-foreground placeholder:text-muted-foreground/60 focus:outline-none focus:ring-2 focus:ring-primary/40",
                                        oninput: move |evt| {
                                            quick_send_input.set(evt.value());
                                            quick_send_err.set(None);
                                        },
                                    }
                                    button {
                                        r#type: "button",
                                        disabled: quick_send_input.read().trim().is_empty(),
                                        class: "px-3.5 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 cursor-pointer disabled:opacity-50",
                                        onclick: move |_| {
                                            let val = quick_send_input.peek().clone();
                                            route_btc_destination.call(val);
                                        },
                                        {tr("wallets.send")}
                                    }
                                }

                                if let Some(ref err) = *quick_send_err.read() {
                                    p { class: "text-xs text-destructive", "{err}" }
                                }
                            }

                            // Unified BTC Receive with beneath-QR transfer-type switcher
                            section { class: "rounded-2xl border border-border bg-card p-5 space-y-4",
                                div { class: "flex items-center gap-2",
                                    DownloadIcon { class: "w-4 h-4 text-emerald-500".to_string() }
                                    h3 { class: "text-sm font-bold text-foreground", {format!("{} · {}", tr("wallets.bitcoin"), tr("wallets.receive"))} }
                                }

                                {
                                    let cur_recv = *receive_type.read();
                                    let qr_payload: Option<(String, String)> = match cur_recv {
                                        #[cfg(feature = "btc")]
                                        ReceiveTransferType::OnChainBitcoin => {
                                            use nostrblue_core::stores::ui::settings_store::OnchainBtcWalletMode;
                                            match btc_onchain_mode {
                                                OnchainBtcWalletMode::FundingKey => btc_funding_addr
                                                    .clone()
                                                    .map(|a| (a, "On-Chain Bitcoin · Funding Key (SegWit)".to_string())),
                                                OnchainBtcWalletMode::NipBc => btc_nipbc_addr
                                                    .clone()
                                                    .map(|a| (a, "On-Chain Bitcoin · NIP-BC Taproot".to_string())),
                                            }
                                        }
                                        #[cfg(feature = "spark")]
                                        ReceiveTransferType::SparkAddress => {
                                            spark_ln_addr
                                                .clone()
                                                .map(|a| (a, "Spark Lightning Address".to_string()))
                                                .or_else(|| spark_addr.clone().map(|a| (a, "Static Spark Address".to_string())))
                                        }
                                        #[cfg(feature = "cashu")]
                                        ReceiveTransferType::CashuLightning => None,
                                        ReceiveTransferType::NwcInvoice => None,
                                        ReceiveTransferType::ClinkOffer => my_clink_offer
                                            .clone()
                                            .map(|o| (o, "Your Profile CLINK Offer".to_string())),
                                    };

                                    rsx! {
                                        if let Some((ref payload, ref subtitle)) = qr_payload {
                                            div { class: "flex flex-col items-center gap-2.5 text-center",
                                                div { class: "bg-white p-3 rounded-xl",
                                                    QrCodeSvg {
                                                        value: payload.clone(),
                                                        label: subtitle.clone(),
                                                        class: "w-40 h-40".to_string(),
                                                    }
                                                }
                                                div { class: "text-xs font-medium text-foreground", "{subtitle}" }
                                                div { class: "text-[11px] font-mono text-muted-foreground break-all",
                                                    "{truncate_middle(payload, 18, 12)}"
                                                }
                                                CopyButton {
                                                    value: payload.clone(),
                                                    label: Some(tr("common.copy")),
                                                }
                                            }
                                        } else {
                                            div { class: "rounded-xl border border-dashed border-border bg-muted/30 p-5 text-center space-y-2",
                                                p { class: "text-xs text-muted-foreground",
                                                    match cur_recv {
                                                        #[cfg(feature = "btc")]
                                                        ReceiveTransferType::OnChainBitcoin => "Enable On-Chain Bitcoin to display your fresh BIP-84 SegWit (bc1q…) or NIP-BC Taproot address.",
                                                        #[cfg(feature = "spark")]
                                                        ReceiveTransferType::SparkAddress => "Open Spark to initialize your wallet or claim a Lightning Address.",
                                                        #[cfg(feature = "cashu")]
                                                        ReceiveTransferType::CashuLightning => "Generate a Cashu Lightning deposit invoice or receive a bearer token.",
                                                        ReceiveTransferType::NwcInvoice => "Create a custom-amount Lightning invoice via your connected NWC wallet.",
                                                        ReceiveTransferType::ClinkOffer => "Add your CLINK Offer (noffer1…) in Edit Profile to display a static receive QR here.",
                                                    }
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: "px-3.5 py-1.5 rounded-xl bg-primary text-primary-foreground text-xs font-semibold cursor-pointer",
                                                    onclick: move |_| match cur_recv {
                                                        #[cfg(feature = "btc")]
                                                        ReceiveTransferType::OnChainBitcoin => {
                                                            let mut op = onchain_prefill;
                                                            op.set(Some(BtcOnChainPrefillAction::Receive));
                                                            on_select_sub.call(BitcoinSubWallet::OnChain);
                                                        }
                                                        #[cfg(feature = "spark")]
                                                        ReceiveTransferType::SparkAddress => {
                                                            let mut sp = spark_prefill;
                                                            sp.set(Some(SparkPrefillAction::Receive));
                                                            on_select_sub.call(BitcoinSubWallet::Spark);
                                                        }
                                                        #[cfg(feature = "cashu")]
                                                        ReceiveTransferType::CashuLightning => {
                                                            let mut cp = cashu_prefill;
                                                            cp.set(Some(CashuPrefillAction::ReceiveLightning));
                                                            on_select_sub.call(BitcoinSubWallet::Cashu);
                                                        }
                                                        ReceiveTransferType::NwcInvoice => {
                                                            let mut np = nwc_prefill;
                                                            np.set(Some(NwcPrefillAction::Receive));
                                                            on_select_sub.call(BitcoinSubWallet::Nwc);
                                                        }
                                                        ReceiveTransferType::ClinkOffer => {
                                                            on_select_sub.call(BitcoinSubWallet::Clink);
                                                        }
                                                    },
                                                    {tr("wallets.receive")}
                                                }
                                            }
                                        }

                                        // Beneath-QR transfer-type switcher
                                        div { class: "flex flex-wrap items-center justify-center gap-1.5 pt-1",
                                            {
                                                #[cfg(feature = "btc")]
                                                {
                                                    rsx! {
                                                        button {
                                                            r#type: "button",
                                                            class: if cur_recv == ReceiveTransferType::OnChainBitcoin {
                                                                "px-2.5 py-1 rounded-full bg-orange-500/15 text-orange-700 dark:text-orange-300 border border-orange-500/30 text-[11px] font-semibold cursor-pointer"
                                                            } else {
                                                                "px-2.5 py-1 rounded-full border border-border bg-background text-[11px] text-muted-foreground hover:text-foreground cursor-pointer"
                                                            },
                                                            onclick: move |_| receive_type.set(ReceiveTransferType::OnChainBitcoin),
                                                            {tr("wallets.onchain")}
                                                        }
                                                    }
                                                }
                                                #[cfg(not(feature = "btc"))]
                                                {
                                                    rsx! {}
                                                }
                                            }
                                            {
                                                #[cfg(feature = "spark")]
                                                {
                                                    rsx! {
                                                        button {
                                                            r#type: "button",
                                                            class: if cur_recv == ReceiveTransferType::SparkAddress {
                                                                "px-2.5 py-1 rounded-full bg-orange-500/15 text-orange-700 dark:text-orange-300 border border-orange-500/30 text-[11px] font-semibold cursor-pointer"
                                                            } else {
                                                                "px-2.5 py-1 rounded-full border border-border bg-background text-[11px] text-muted-foreground hover:text-foreground cursor-pointer"
                                                            },
                                                            onclick: move |_| receive_type.set(ReceiveTransferType::SparkAddress),
                                                            "Spark"
                                                        }
                                                    }
                                                }
                                                #[cfg(not(feature = "spark"))]
                                                {
                                                    rsx! {}
                                                }
                                            }
                                            {
                                                #[cfg(feature = "cashu")]
                                                {
                                                    rsx! {
                                                        button {
                                                            r#type: "button",
                                                            class: if cur_recv == ReceiveTransferType::CashuLightning {
                                                                "px-2.5 py-1 rounded-full bg-blue-500/15 text-blue-700 dark:text-blue-300 border border-blue-500/30 text-[11px] font-semibold cursor-pointer"
                                                            } else {
                                                                "px-2.5 py-1 rounded-full border border-border bg-background text-[11px] text-muted-foreground hover:text-foreground cursor-pointer"
                                                            },
                                                            onclick: move |_| receive_type.set(ReceiveTransferType::CashuLightning),
                                                            {tr("nav.cashu")}
                                                        }
                                                    }
                                                }
                                                #[cfg(not(feature = "cashu"))]
                                                {
                                                    rsx! {}
                                                }
                                            }
                                            button {
                                                r#type: "button",
                                                class: if cur_recv == ReceiveTransferType::NwcInvoice {
                                                    "px-2.5 py-1 rounded-full bg-purple-500/15 text-purple-700 dark:text-purple-300 border border-purple-500/30 text-[11px] font-semibold cursor-pointer"
                                                } else {
                                                    "px-2.5 py-1 rounded-full border border-border bg-background text-[11px] text-muted-foreground hover:text-foreground cursor-pointer"
                                                },
                                                onclick: move |_| receive_type.set(ReceiveTransferType::NwcInvoice),
                                                "NWC"
                                            }
                                            button {
                                                r#type: "button",
                                                class: if cur_recv == ReceiveTransferType::ClinkOffer {
                                                    "px-2.5 py-1 rounded-full bg-amber-500/15 text-amber-700 dark:text-amber-300 border border-amber-500/30 text-[11px] font-semibold cursor-pointer"
                                                } else {
                                                    "px-2.5 py-1 rounded-full border border-border bg-background text-[11px] text-muted-foreground hover:text-foreground cursor-pointer"
                                                },
                                                onclick: move |_| receive_type.set(ReceiveTransferType::ClinkOffer),
                                                "CLINK Offer"
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        // Provider Cards Grid
                        div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                            {
                                #[cfg(feature = "btc")]
                                {
                                    rsx! {
                                        button {
                                            r#type: "button",
                                            class: "rounded-2xl border border-border bg-card hover:bg-accent/40 p-4 flex items-center justify-between gap-3 text-start transition cursor-pointer",
                                            onclick: move |_| on_select_sub.call(BitcoinSubWallet::OnChain),
                                            div { class: "flex items-center gap-3 min-w-0",
                                                div { class: "w-9 h-9 rounded-full bg-orange-500/12 text-orange-600 dark:text-orange-400 flex items-center justify-center shrink-0",
                                                    BitcoinIcon { class: "w-4 h-4".to_string() }
                                                }
                                                div { class: "min-w-0",
                                                    div { class: "text-sm font-semibold text-foreground", {format!("{} {} (L1)", tr("wallets.bitcoin"), tr("wallets.onchain"))} }
                                                    div { class: "text-xs text-muted-foreground truncate",
                                                        if btc_onchain_syncing {
                                                            "Syncing Esplora…"
                                                        } else if btc_onchain_ready {
                                                            "SegWit + NIP-BC · Ready"
                                                        } else {
                                                            "Opt-in L1 · SegWit & NIP-BC"
                                                        }
                                                    }
                                                }
                                            }
                                            div { class: "flex items-center gap-1.5 shrink-0",
                                                div { class: "text-end space-y-0.5",
                                                    div { class: "font-mono text-sm font-semibold tabular-nums text-foreground",
                                                        if hide_balances {
                                                            "••••"
                                                        } else {
                                                            "{format_sats_exact(btc_onchain_sats)}"
                                                        }
                                                    }
                                                    if !hide_balances && btc_onchain_nipbc_sats > 0 {
                                                        span { class: "px-1.5 py-0.5 rounded-full bg-orange-500/12 text-orange-700 dark:text-orange-300 font-mono text-[10px] font-semibold tabular-nums",
                                                            "{format_sats_exact(btc_onchain_nipbc_sats)} NIP-BC"
                                                        }
                                                    }
                                                }
                                                ChevronRightIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                                            }
                                        }
                                    }
                                }
                                #[cfg(not(feature = "btc"))]
                                {
                                    rsx! {}
                                }
                            }
                            {
                                #[cfg(feature = "spark")]
                                {
                                    rsx! {
                                        button {
                                            r#type: "button",
                                            class: "rounded-2xl border border-border bg-card hover:bg-accent/40 p-4 flex items-center justify-between gap-3 text-start transition cursor-pointer",
                                            onclick: move |_| on_select_sub.call(BitcoinSubWallet::Spark),
                                            div { class: "flex items-center gap-3 min-w-0",
                                                div { class: "w-9 h-9 rounded-full bg-orange-500/12 text-orange-600 dark:text-orange-400 flex items-center justify-center shrink-0",
                                                    BoltIcon { class: "w-4 h-4".to_string() }
                                                }
                                                div { class: "min-w-0",
                                                    div { class: "text-sm font-semibold text-foreground", {format!("{} ({})", tr("nav.spark_wallet"), tr("wallets.lightning"))} }
                                                    div { class: "text-xs text-muted-foreground truncate",
                                                        if spark_ready { "Self-custodial L2 · Ready" } else { "Tap to set up" }
                                                    }
                                                }
                                            }
                                            div { class: "flex items-center gap-1.5 shrink-0",
                                                span { class: "font-mono text-sm font-semibold tabular-nums text-foreground",
                                                    if hide_balances { "••••" } else { "{format_sats_exact(spark_sats)}" }
                                                }
                                                ChevronRightIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                                            }
                                        }
                                    }
                                }
                                #[cfg(not(feature = "spark"))]
                                {
                                    rsx! {}
                                }
                            }

                            {
                                #[cfg(feature = "cashu")]
                                {
                                    rsx! {
                                        button {
                                            r#type: "button",
                                            class: "rounded-2xl border border-border bg-card hover:bg-accent/40 p-4 flex items-center justify-between gap-3 text-start transition cursor-pointer",
                                            onclick: move |_| on_select_sub.call(BitcoinSubWallet::Cashu),
                                            div { class: "flex items-center gap-3 min-w-0",
                                                div { class: "w-9 h-9 rounded-full bg-blue-500/12 text-blue-600 dark:text-blue-400 flex items-center justify-center shrink-0",
                                                    WalletIcon { class: "w-4 h-4".to_string() }
                                                }
                                                div { class: "min-w-0",
                                                    div { class: "text-sm font-semibold text-foreground", {format!("{} eCash", tr("nav.cashu"))} }
                                                    div { class: "text-xs text-muted-foreground truncate",
                                                        if cashu_loading {
                                                            "Syncing NIP-60 proofs…"
                                                        } else if cashu_ready {
                                                            "NIP-60/61 · Ready"
                                                        } else {
                                                            "Tap to initialize"
                                                        }
                                                    }
                                                }
                                            }
                                            div { class: "flex items-center gap-1.5 shrink-0",
                                                div { class: "text-end space-y-0.5",
                                                    div { class: "font-mono text-sm font-semibold tabular-nums text-foreground",
                                                        if hide_balances {
                                                            "••••"
                                                        } else if cashu_loading
                                                            && cashu_sats == 0
                                                            && cashu_other_units.is_empty()
                                                        {
                                                            "Syncing…"
                                                        } else if cashu_sats == 0 && !cashu_other_units.is_empty() {
                                                            if let Some((first_u, first_amt)) = cashu_other_units.first() {
                                                                "{format_cashu_amount(*first_amt, first_u)}"
                                                            }
                                                        } else {
                                                            "{format_sats_exact(cashu_sats)}"
                                                        }
                                                    }
                                                    if !hide_balances {
                                                        {
                                                            let skip_count = if cashu_sats == 0 { 1 } else { 0 };
                                                            let badge_units: Vec<&(String, u64)> =
                                                                cashu_other_units.iter().skip(skip_count).collect();
                                                            rsx! {
                                                                if !badge_units.is_empty() {
                                                                    div { class: "flex flex-wrap justify-end gap-1",
                                                                        for (u, amt) in badge_units {
                                                                            span {
                                                                                key: "btc-hub-cashu-unit-{u}",
                                                                                class: "px-1.5 py-0.5 rounded-full bg-blue-500/12 text-blue-700 dark:text-blue-300 font-mono text-[10px] font-semibold tabular-nums",
                                                                                "+ {format_cashu_amount_short(*amt, u)}"
                                                                            }
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                                ChevronRightIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                                            }
                                        }
                                    }
                                }
                                #[cfg(not(feature = "cashu"))]
                                {
                                    rsx! {}
                                }
                            }

                            button {
                                r#type: "button",
                                class: "rounded-2xl border border-border bg-card hover:bg-accent/40 p-4 flex items-center justify-between gap-3 text-start transition cursor-pointer",
                                onclick: move |_| on_select_sub.call(BitcoinSubWallet::Nwc),
                                div { class: "flex items-center gap-3 min-w-0",
                                    div { class: "w-9 h-9 rounded-full bg-purple-500/12 text-purple-600 dark:text-purple-400 flex items-center justify-center shrink-0",
                                        LinkIcon { class: "w-4 h-4".to_string() }
                                    }
                                    div { class: "min-w-0",
                                        div { class: "text-sm font-semibold text-foreground truncate", "{nwc_alias}" }
                                        div { class: "text-xs text-muted-foreground",
                                            if nwc_connected {
                                                {format!("{} · NIP-47", tr("wallets.lightning"))}
                                            } else {
                                                "Not connected"
                                            }
                                        }
                                    }
                                }
                                div { class: "flex items-center gap-1.5 shrink-0",
                                    span { class: "font-mono text-sm font-semibold tabular-nums text-foreground",
                                        if !nwc_connected {
                                            "Connect"
                                        } else if hide_balances {
                                            "••••"
                                        } else {
                                            "{format_sats_exact(nwc_sats)}"
                                        }
                                    }
                                    ChevronRightIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                                }
                            }

                            button {
                                r#type: "button",
                                class: "rounded-2xl border border-border bg-card hover:bg-accent/40 p-4 flex items-center justify-between gap-3 text-start transition cursor-pointer",
                                onclick: move |_| on_select_sub.call(BitcoinSubWallet::Clink),
                                div { class: "flex items-center gap-3 min-w-0",
                                    div { class: "w-9 h-9 rounded-full bg-amber-500/12 text-amber-600 dark:text-amber-400 flex items-center justify-center shrink-0",
                                        BoltIcon { class: "w-4 h-4".to_string() }
                                    }
                                    div { class: "min-w-0",
                                        div { class: "text-sm font-semibold text-foreground", "CLINK Debits" }
                                        div { class: "text-xs text-muted-foreground truncate",
                                            if let Some(ref d) = clink_active {
                                                "{d.alias} · Spend-only · Remote balance"
                                            } else {
                                                "Connect ndebit1… or pay noffer1…"
                                            }
                                        }
                                    }
                                }
                                ChevronRightIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                            }
                        }

                        // Shortcut to Internal Move
                        button {
                            r#type: "button",
                            class: "w-full rounded-2xl border border-border bg-muted/30 hover:bg-accent/40 p-3.5 flex items-center justify-between gap-3 text-start transition cursor-pointer",
                            onclick: move |_| on_select_sub.call(BitcoinSubWallet::Move),
                            div { class: "flex items-center gap-2.5",
                                ArrowsExchangeIcon { class: "w-4 h-4 text-orange-500".to_string() }
                                span { class: "text-xs font-semibold text-foreground",
                                    "Move Bitcoin between Spark, Cashu, NWC & CLINK"
                                }
                            }
                            ChevronRightIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                        }
                    }
                },
                #[cfg(feature = "btc")]
                BitcoinSubWallet::OnChain => rsx! {
                    BtcOnChainWorkspace {
                        initial_tab: tab.clone(),
                        external_prefill: Some(onchain_prefill),
                        on_tab_change: move |t| on_tab_change.call(t),
                    }
                },
                #[cfg(feature = "spark")]
                BitcoinSubWallet::Spark => rsx! {
                    SparkWalletWorkspace {
                        initial_tab: tab.clone(),
                        external_prefill: Some(spark_prefill),
                        on_tab_change: move |t| on_tab_change.call(t),
                    }
                },
                #[cfg(feature = "cashu")]
                BitcoinSubWallet::Cashu => rsx! {
                    CashuWalletWorkspace {
                        initial_tab: tab.clone(),
                        external_prefill: Some(cashu_prefill),
                        on_tab_change: move |t| on_tab_change.call(t),
                    }
                },
                BitcoinSubWallet::Nwc => rsx! {
                    NwcWalletWorkspace {
                        initial_tab: tab.clone(),
                        external_prefill: Some(nwc_prefill),
                        on_tab_change: move |t| on_tab_change.call(t),
                    }
                },
                BitcoinSubWallet::Clink => rsx! {
                    ClinkDebitWorkspace {
                        external_prefill: Some(clink_prefill),
                    }
                },
                BitcoinSubWallet::Move => rsx! {
                    BitcoinMovePanel {}
                },
            }

            if *offer_sheet_open.read() {
                ClinkOfferPaySheet {
                    open: offer_sheet_open,
                    offer_bech32: offer_sheet_bech32.read().clone(),
                    recipient_pubkey: offer_sheet_recipient.read().clone(),
                    on_close: move |_| offer_sheet_open.set(false),
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct BtcRouteAvailability {
    pub(super) btc_onchain_enabled: bool,
    pub(super) btc_onchain_ready: bool,
    pub(super) spark_enabled: bool,
    pub(super) spark_ready: bool,
    pub(super) nwc_connected: bool,
    pub(super) cashu_enabled: bool,
    pub(super) cashu_ready: bool,
    pub(super) clink_active: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum BtcDestinationRoute {
    ClinkOffer(String),
    ClinkDebit(String),
    BtcOnChainSend {
        target: String,
        amount_sats: Option<u64>,
    },
    SparkSend(String),
    NwcPayInvoice(String),
    CashuSendLightning(String),
    ClinkPayInvoice(String),
    CashuClaimToken(String),
    CashuPayRequest(String),
    Error(String),
}

/// Snapshot the user's configured BTC rail spend-priority list without subscribing.
pub(super) fn current_btc_spend_priority_rails() -> Vec<String> {
    let settings = SETTINGS.peek().clone();
    settings
        .payments
        .effective_ordered_rails_for_asset(PaymentAssetKind::BtcSats, &settings)
}

fn route_btc_lightning_target(
    target: String,
    avail: BtcRouteAvailability,
    ordered_rails: &[String],
    empty_err: &str,
) -> BtcDestinationRoute {
    for rail_id in ordered_rails {
        match rail_id.as_str() {
            rail_ids::SPARK if avail.spark_enabled && avail.spark_ready => {
                return BtcDestinationRoute::SparkSend(target);
            }
            rail_ids::NWC if avail.nwc_connected => {
                return BtcDestinationRoute::NwcPayInvoice(target);
            }
            rail_ids::CASHU_LIGHTNING if avail.cashu_enabled && avail.cashu_ready => {
                return BtcDestinationRoute::CashuSendLightning(target);
            }
            rail_ids::CLINK_DEBIT if avail.clink_active => {
                return BtcDestinationRoute::ClinkPayInvoice(target);
            }
            _ => {}
        }
    }
    // Fallback if the ready rail was not listed in `ordered_rails` (e.g. legacy/default config).
    if avail.spark_enabled && avail.spark_ready {
        return BtcDestinationRoute::SparkSend(target);
    }
    if avail.nwc_connected {
        return BtcDestinationRoute::NwcPayInvoice(target);
    }
    if avail.cashu_enabled && avail.cashu_ready {
        return BtcDestinationRoute::CashuSendLightning(target);
    }
    if avail.clink_active {
        return BtcDestinationRoute::ClinkPayInvoice(target);
    }
    BtcDestinationRoute::Error(empty_err.to_string())
}

pub(super) fn route_bolt11_by_readiness(
    inv: String,
    avail: BtcRouteAvailability,
    ordered_rails: &[String],
) -> BtcDestinationRoute {
    route_btc_lightning_target(
        inv,
        avail,
        ordered_rails,
        "Connect Spark, Cashu, NWC, or CLINK Debit first to pay this invoice.",
    )
}

pub(super) fn route_lnurl_by_readiness(
    target: String,
    avail: BtcRouteAvailability,
    ordered_rails: &[String],
) -> BtcDestinationRoute {
    match route_btc_lightning_target(
        target.clone(),
        avail,
        ordered_rails,
        "Connect Spark, NWC, Cashu, or CLINK Debit first to pay this Lightning Address or LNURL.",
    ) {
        BtcDestinationRoute::Error(_) if avail.spark_enabled => {
            BtcDestinationRoute::SparkSend(target)
        }
        other => other,
    }
}

pub(super) fn plan_btc_destination_route(
    input: UniversalWalletInput,
    avail: BtcRouteAvailability,
    ordered_rails: &[String],
) -> BtcDestinationRoute {
    match input {
        UniversalWalletInput::Clink(ClinkPointer::Offer(offer)) => match offer.encode() {
            Ok(encoded) => BtcDestinationRoute::ClinkOffer(encoded),
            Err(_) => BtcDestinationRoute::Error("Invalid CLINK offer pointer.".to_string()),
        },
        UniversalWalletInput::Clink(ClinkPointer::Debit(debit)) => match debit.encode() {
            Ok(encoded) => BtcDestinationRoute::ClinkDebit(encoded),
            Err(_) => BtcDestinationRoute::Error("Invalid CLINK debit pointer.".to_string()),
        },
        UniversalWalletInput::Lightning(ParsedLightningInput::Bolt11 { invoice: inv })
        | UniversalWalletInput::Spark(ParsedSparkInput::Bolt11Invoice { invoice: inv }) => {
            route_bolt11_by_readiness(inv, avail, ordered_rails)
        }
        UniversalWalletInput::Lightning(ParsedLightningInput::Bolt12Offer { offer }) => {
            if avail.cashu_enabled {
                BtcDestinationRoute::CashuSendLightning(offer)
            } else {
                BtcDestinationRoute::Error(
                    "BOLT12 offers require Cashu eCash (NUT-25); Spark does not support BOLT12."
                        .to_string(),
                )
            }
        }
        UniversalWalletInput::BitcoinOnchain {
            raw,
            address,
            amount_sats,
            ..
        } => {
            let target = address.unwrap_or(raw);
            if avail.btc_onchain_enabled && (avail.btc_onchain_ready || !avail.spark_enabled) {
                BtcDestinationRoute::BtcOnChainSend {
                    target,
                    amount_sats,
                }
            } else if avail.spark_enabled {
                BtcDestinationRoute::SparkSend(target)
            } else if avail.btc_onchain_enabled {
                BtcDestinationRoute::BtcOnChainSend {
                    target,
                    amount_sats,
                }
            } else {
                BtcDestinationRoute::Error(
                    "Enable Bitcoin On-Chain or Spark Lightning to send to Bitcoin L1 addresses."
                        .to_string(),
                )
            }
        }
        UniversalWalletInput::Lightning(ParsedLightningInput::LightningAddress {
            address: addr,
        })
        | UniversalWalletInput::Lightning(ParsedLightningInput::Lnurl { lnurl: addr })
        | UniversalWalletInput::Spark(ParsedSparkInput::LightningAddress { address: addr })
        | UniversalWalletInput::Spark(ParsedSparkInput::Lnurl { lnurl: addr }) => {
            route_lnurl_by_readiness(addr, avail, ordered_rails)
        }
        UniversalWalletInput::Spark(ParsedSparkInput::SparkBech32m { raw: addr, .. }) => {
            if avail.spark_enabled {
                BtcDestinationRoute::SparkSend(addr)
            } else {
                BtcDestinationRoute::Error(
                    "Enable Spark Lightning to pay Spark addresses directly.".to_string(),
                )
            }
        }
        UniversalWalletInput::Spark(ParsedSparkInput::BitcoinOnchain { raw: addr }) => {
            if avail.btc_onchain_enabled && (avail.btc_onchain_ready || !avail.spark_enabled) {
                BtcDestinationRoute::BtcOnChainSend {
                    target: addr,
                    amount_sats: None,
                }
            } else if avail.spark_enabled {
                BtcDestinationRoute::SparkSend(addr)
            } else {
                BtcDestinationRoute::Error(
                    "Enable Bitcoin On-Chain or Spark Lightning to pay Bitcoin L1 addresses."
                        .to_string(),
                )
            }
        }
        UniversalWalletInput::BitcoinUnified(uri) => {
            if let Some(inv) = uri.lightning {
                match route_bolt11_by_readiness(inv.clone(), avail, ordered_rails) {
                    BtcDestinationRoute::Error(_) if avail.spark_enabled => {
                        return BtcDestinationRoute::SparkSend(inv);
                    }
                    other => return other,
                }
            }
            if let Some(offer) = uri.bolt12_offer {
                if avail.cashu_enabled {
                    return BtcDestinationRoute::CashuSendLightning(offer);
                }
                if uri.onchain_address.is_none() {
                    return BtcDestinationRoute::Error(
                        "BOLT12 offers require Cashu eCash (NUT-25).".to_string(),
                    );
                }
            }
            let target = uri.onchain_address.unwrap_or(uri.raw);
            if avail.btc_onchain_enabled && (avail.btc_onchain_ready || !avail.spark_enabled) {
                BtcDestinationRoute::BtcOnChainSend {
                    target,
                    amount_sats: uri.amount_sats,
                }
            } else if avail.spark_enabled {
                BtcDestinationRoute::SparkSend(target)
            } else {
                BtcDestinationRoute::Error(
                    "Enable Bitcoin On-Chain or Spark Lightning to settle BIP-321 Bitcoin URIs."
                        .to_string(),
                )
            }
        }
        UniversalWalletInput::Cashu(ParsedCashuInput::Token { raw_token: tok })
        | UniversalWalletInput::Cashu(ParsedCashuInput::UrFragment { raw_ur: tok }) => {
            if avail.cashu_enabled {
                BtcDestinationRoute::CashuClaimToken(tok)
            } else {
                BtcDestinationRoute::Error("Enable Cashu eCash to claim tokens.".to_string())
            }
        }
        UniversalWalletInput::Cashu(ParsedCashuInput::PaymentRequest { raw_request: req }) => {
            if avail.cashu_enabled {
                BtcDestinationRoute::CashuPayRequest(req)
            } else {
                BtcDestinationRoute::Error(
                    "Enable Cashu eCash to pay Cashu requests.".to_string(),
                )
            }
        }
        _ => BtcDestinationRoute::Error(
            "Enter a valid BOLT11 invoice, BOLT12 offer, Lightning Address, CLINK noffer1…, BIP-321 URI, or Cashu token."
                .to_string(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostrblue_protocol::wallet_uri::Bip321Uri;

    fn default_order() -> Vec<String> {
        vec![
            rail_ids::SPARK.to_string(),
            rail_ids::NWC.to_string(),
            rail_ids::CASHU_LIGHTNING.to_string(),
            rail_ids::CLINK_DEBIT.to_string(),
        ]
    }

    #[test]
    fn bolt12_offer_and_bip321_lno_route_to_cashu_not_spark() {
        let avail = BtcRouteAvailability {
            btc_onchain_enabled: true,
            btc_onchain_ready: false,
            spark_enabled: true,
            spark_ready: true,
            nwc_connected: true,
            cashu_enabled: true,
            cashu_ready: true,
            clink_active: true,
        };
        let order = default_order();
        assert_eq!(
            plan_btc_destination_route(
                UniversalWalletInput::Lightning(ParsedLightningInput::Bolt12Offer {
                    offer: "lno1example".to_string(),
                }),
                avail,
                &order,
            ),
            BtcDestinationRoute::CashuSendLightning("lno1example".to_string())
        );

        let bip_lno = Bip321Uri {
            raw: "bitcoin:?lno=lno1example".to_string(),
            onchain_address: None,
            amount_sats: None,
            lightning: None,
            bolt12_offer: Some("lno1example".to_string()),
            label: None,
            message: None,
        };
        assert_eq!(
            plan_btc_destination_route(UniversalWalletInput::BitcoinUnified(bip_lno), avail, &order),
            BtcDestinationRoute::CashuSendLightning("lno1example".to_string())
        );
    }

    #[test]
    fn bip321_lightning_falls_back_to_nwc_cashu_clink_when_spark_not_ready() {
        let bip_ln = Bip321Uri {
            raw: "bitcoin:bc1qtest?lightning=lnbc10u1p".to_string(),
            onchain_address: Some("bc1qtest".to_string()),
            amount_sats: None,
            lightning: Some("lnbc10u1p".to_string()),
            bolt12_offer: None,
            label: None,
            message: None,
        };
        let order = default_order();
        assert_eq!(
            plan_btc_destination_route(
                UniversalWalletInput::BitcoinUnified(bip_ln.clone()),
                BtcRouteAvailability {
                    btc_onchain_enabled: true,
                    btc_onchain_ready: false,
                    spark_enabled: true,
                    spark_ready: false,
                    nwc_connected: true,
                    cashu_enabled: true,
                    cashu_ready: true,
                    clink_active: true,
                },
                &order,
            ),
            BtcDestinationRoute::NwcPayInvoice("lnbc10u1p".to_string())
        );
        assert_eq!(
            plan_btc_destination_route(
                UniversalWalletInput::BitcoinUnified(bip_ln.clone()),
                BtcRouteAvailability {
                    btc_onchain_enabled: true,
                    btc_onchain_ready: false,
                    spark_enabled: true,
                    spark_ready: false,
                    nwc_connected: false,
                    cashu_enabled: true,
                    cashu_ready: true,
                    clink_active: true,
                },
                &order,
            ),
            BtcDestinationRoute::CashuSendLightning("lnbc10u1p".to_string())
        );
        assert_eq!(
            plan_btc_destination_route(
                UniversalWalletInput::BitcoinUnified(bip_ln),
                BtcRouteAvailability {
                    btc_onchain_enabled: true,
                    btc_onchain_ready: false,
                    spark_enabled: true,
                    spark_ready: false,
                    nwc_connected: false,
                    cashu_enabled: true,
                    cashu_ready: false,
                    clink_active: true,
                },
                &order,
            ),
            BtcDestinationRoute::ClinkPayInvoice("lnbc10u1p".to_string())
        );
    }

    #[test]
    fn bolt11_and_lnurl_honor_custom_spend_priority_and_work_without_spark() {
        let all_ready = BtcRouteAvailability {
            btc_onchain_enabled: true,
            btc_onchain_ready: true,
            spark_enabled: true,
            spark_ready: true,
            nwc_connected: true,
            cashu_enabled: true,
            cashu_ready: true,
            clink_active: true,
        };
        let nwc_first = vec![
            rail_ids::NWC.to_string(),
            rail_ids::CASHU_LIGHTNING.to_string(),
            rail_ids::SPARK.to_string(),
            rail_ids::CLINK_DEBIT.to_string(),
        ];
        assert_eq!(
            route_bolt11_by_readiness("lnbc10u1p".to_string(), all_ready, &nwc_first),
            BtcDestinationRoute::NwcPayInvoice("lnbc10u1p".to_string())
        );
        assert_eq!(
            plan_btc_destination_route(
                UniversalWalletInput::Lightning(ParsedLightningInput::LightningAddress {
                    address: "alice@example.com".to_string(),
                }),
                all_ready,
                &nwc_first,
            ),
            BtcDestinationRoute::NwcPayInvoice("alice@example.com".to_string())
        );

        let cashu_first = vec![
            rail_ids::CASHU_LIGHTNING.to_string(),
            rail_ids::CLINK_DEBIT.to_string(),
        ];
        let no_spark = BtcRouteAvailability {
            spark_enabled: false,
            spark_ready: false,
            ..all_ready
        };
        assert_eq!(
            plan_btc_destination_route(
                UniversalWalletInput::Lightning(ParsedLightningInput::Lnurl {
                    lnurl: "lnurl1dp68gurn8ghj7mrww4exctnxd9shg6npvchxxmmd9akxuatjd3cz7".to_string(),
                }),
                no_spark,
                &cashu_first,
            ),
            BtcDestinationRoute::CashuSendLightning(
                "lnurl1dp68gurn8ghj7mrww4exctnxd9shg6npvchxxmmd9akxuatjd3cz7".to_string()
            )
        );

        let clink_only = BtcRouteAvailability {
            btc_onchain_enabled: false,
            btc_onchain_ready: false,
            spark_enabled: false,
            spark_ready: false,
            nwc_connected: false,
            cashu_enabled: false,
            cashu_ready: false,
            clink_active: true,
        };
        assert_eq!(
            plan_btc_destination_route(
                UniversalWalletInput::Lightning(ParsedLightningInput::LightningAddress {
                    address: "bob@example.com".to_string(),
                }),
                clink_only,
                &default_order(),
            ),
            BtcDestinationRoute::ClinkPayInvoice("bob@example.com".to_string())
        );
    }

    #[test]
    fn onchain_btc_destination_routes_to_onchain_workspace_when_ready() {
        let onchain_input = UniversalWalletInput::BitcoinOnchain {
            raw: "bitcoin:bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4?amount=0.001".to_string(),
            address: Some("bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4".to_string()),
            amount_sats: Some(100_000),
            label: None,
            message: None,
        };
        let order = default_order();
        assert_eq!(
            plan_btc_destination_route(
                onchain_input,
                BtcRouteAvailability {
                    btc_onchain_enabled: true,
                    btc_onchain_ready: true,
                    spark_enabled: true,
                    spark_ready: true,
                    nwc_connected: false,
                    cashu_enabled: false,
                    cashu_ready: false,
                    clink_active: false,
                },
                &order,
            ),
            BtcDestinationRoute::BtcOnChainSend {
                target: "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4".to_string(),
                amount_sats: Some(100_000),
            }
        );

        #[cfg(feature = "btc")]
        {
            assert_eq!(BitcoinSubWallet::from_param(Some("onchain")), BitcoinSubWallet::OnChain);
            assert_eq!(BitcoinSubWallet::OnChain.as_param(), Some("onchain"));
            assert_eq!(BitcoinSubWallet::OnChain.label(), "On-Chain");
        }
    }
}
