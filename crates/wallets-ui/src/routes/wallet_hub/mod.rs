//! Unified Multi-Currency `/wallet` Hub Route (`/wallet?:asset&:wallet&:tab&:uri`).
//!
//! Strictly FOSS-only (compiled out 100% on `playstore`). Groups Bitcoin
//! (`Spark`, `Cashu`, `NWC`, `CLINK`, `Move`) alongside `Bitcoin Cash` and
//! `Scruple` behind a persistent currency switcher bar, Privacy Eye toggle,
//! Universal QR Scanner, frame-0 cached balances, and deep-link `uri` router.

pub mod activity;
pub mod add_wallet_sheet;
pub mod btc_hub;
pub mod move_panel;
pub mod portfolio;
pub mod qr_modal;

use dioxus::prelude::*;
use nostrblue_protocol::clink::ClinkPointer;
use nostrblue_protocol::spark_uri::ParsedSparkInput;
use nostrblue_protocol::wallet_uri::{ParsedCashuInput, ParsedLightningInput, UniversalWalletInput};
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use zeroize::{Zeroize, Zeroizing};

use add_wallet_sheet::{AddWalletAction, AddWalletSheet};
use btc_hub::{
    current_btc_spend_priority_rails, route_bolt11_by_readiness, route_lnurl_by_readiness,
    BitcoinHub, BitcoinPrefillChannels, BitcoinSubWallet, BtcDestinationRoute,
    BtcRouteAvailability,
};
use portfolio::PortfolioOverview;
use qr_modal::UniversalWalletQrModal;

#[cfg(feature = "bch")]
use crate::components::bch::{BchPrefillAction, BchWalletWorkspace};
#[cfg(feature = "btc")]
use crate::components::btc::BtcOnChainPrefillAction;
#[cfg(feature = "cashu")]
use crate::components::cashu::CashuPrefillAction;
use crate::components::clink::{AddClinkDebitModal, ClinkOfferPaySheet, ClinkPrefillAction};
use crate::components::icons::{
    AlertTriangleIcon, EyeIcon, EyeOffIcon, PlusIcon, QrCodeIcon, RefreshIcon, SettingsIcon,
    WalletIcon, XIcon,
};
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::nwc::NwcPrefillAction;
#[cfg(feature = "scruple")]
use crate::components::scruple::{ScruplePrefillAction, ScrupleWalletWorkspace};
#[cfg(feature = "spark")]
use crate::components::spark::SparkPrefillAction;
use crate::components::wallet_shared::{is_balance_hidden, truncate_middle};
use crate::components::{Modal, PublishQueueIndicator};
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::stores::ui::i18n::tr;
use crate::stores::ui::settings_store::{self, AppSettingsStoreExt, SETTINGS};
use crate::stores::{auth_store, clink_store, nostr_client, nwc_store, wallet_balance_cache};

const LAST_ASSET_STORAGE_KEY: &str = "wallet_hub_last_asset";

/// Top-level currency switcher tab in `/wallet`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WalletAssetTab {
    #[default]
    Overview,
    Bitcoin,
    #[cfg(feature = "bch")]
    Bch,
    #[cfg(feature = "scruple")]
    Scruple,
}

impl WalletAssetTab {
    pub fn from_param(asset: Option<&str>) -> Option<Self> {
        match asset.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("all") | Some("overview") | Some("portfolio") => Some(Self::Overview),
            Some("btc") | Some("bitcoin") => Some(Self::Bitcoin),
            #[cfg(feature = "bch")]
            Some("bch") | Some("bitcoincash") => Some(Self::Bch),
            #[cfg(feature = "scruple")]
            Some("xsl") | Some("scruple") => Some(Self::Scruple),
            _ => None,
        }
    }

    pub const fn as_param(self) -> &'static str {
        match self {
            Self::Overview => "all",
            Self::Bitcoin => "btc",
            #[cfg(feature = "bch")]
            Self::Bch => "bch",
            #[cfg(feature = "scruple")]
            Self::Scruple => "xsl",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Bitcoin => "Bitcoin",
            #[cfg(feature = "bch")]
            Self::Bch => "Bitcoin Cash",
            #[cfg(feature = "scruple")]
            Self::Scruple => "Scruple",
        }
    }

    pub fn display_label(self) -> String {
        match self {
            Self::Overview => tr("wallets.overview"),
            Self::Bitcoin => tr("wallets.bitcoin"),
            #[cfg(feature = "bch")]
            Self::Bch => tr("nav.bch_wallet"),
            #[cfg(feature = "scruple")]
            Self::Scruple => tr("nav.scruple_wallet"),
        }
    }
}

#[component]
pub fn WalletHub(
    #[props(default)]
    asset: Option<String>,
    #[props(default)]
    wallet: Option<String>,
    #[props(default)]
    tab: Option<String>,
    #[props(default)]
    uri: Option<String>,
) -> Element {
    let navigator = use_navigator();

    // Determine initial asset: explicit `?asset=` wins; otherwise honor `wallet_hub_default_view == "last"`.
    let resolved_asset = WalletAssetTab::from_param(asset.as_deref()).unwrap_or_else(|| {
        if wallet.is_some() {
            return WalletAssetTab::Bitcoin;
        }
        if SETTINGS.resolve().payments().peek().wallet_hub_default_view == "last"
            && let Some(saved) = crate::platform::storage::get_string(LAST_ASSET_STORAGE_KEY)
            && let Some(parsed) = WalletAssetTab::from_param(Some(&saved))
        {
            return parsed;
        }
        WalletAssetTab::Overview
    });
    let resolved_sub = BitcoinSubWallet::from_param(wallet.as_deref());

    let mut active_asset = use_signal(move || resolved_asset);
    let mut active_btc_sub = use_signal(move || resolved_sub);

    // Sync query param changes into local state when navigating externally.
    let mut last_query_key = use_signal(|| (asset.clone(), wallet.clone()));
    if *last_query_key.peek() != (asset.clone(), wallet.clone()) {
        last_query_key.set((asset.clone(), wallet.clone()));
        if let Some(a) = WalletAssetTab::from_param(asset.as_deref()) {
            active_asset.set(a);
        } else if wallet.is_some() {
            active_asset.set(WalletAssetTab::Bitcoin);
        }
        active_btc_sub.set(BitcoinSubWallet::from_param(wallet.as_deref()));
    }

    let mut refreshing = use_signal(|| false);
    let mut qr_modal_open = use_signal(|| false);
    let mut add_sheet_open = use_signal(|| false);
    let mut offer_sheet_open = use_signal(|| false);
    let mut offer_sheet_bech32 = use_signal(String::new);
    let mut offer_sheet_recipient = use_signal(|| Option::<String>::None);
    let mut add_debit_modal_open = use_signal(|| false);
    let mut add_debit_initial = use_signal(|| Option::<String>::None);
    let mut scanned_nwc_uri = use_signal(|| Option::<String>::None);
    let mut nwc_modal_open = use_signal(|| false);
    let mut nwc_connect_remember = use_signal(|| true);
    let mut nwc_connecting = use_signal(|| false);
    let mut nwc_connect_error = use_signal(|| Option::<String>::None);
    let mut last_handled_uri = use_signal(|| Option::<String>::None);
    let recipient_lookup_guard = crate::hooks::use_stale_guard();
    let toast = consume_toast();
    #[cfg(feature = "scruple")]
    let mut scruple_deep_uri = use_signal(|| Option::<String>::None);

    dioxus::core::use_drop(move || {
        if let Ok(mut guard) = scanned_nwc_uri.try_write()
            && let Some(ref mut s) = *guard
        {
            s.zeroize();
        }
    });

    // Per-workspace prefill channels
    #[cfg(feature = "btc")]
    let mut btc_onchain_prefill = use_signal(|| Option::<BtcOnChainPrefillAction>::None);
    #[cfg(feature = "spark")]
    let mut spark_prefill = use_signal(|| Option::<SparkPrefillAction>::None);
    #[cfg(feature = "cashu")]
    let mut cashu_prefill = use_signal(|| Option::<CashuPrefillAction>::None);
    let mut nwc_prefill = use_signal(|| Option::<NwcPrefillAction>::None);
    let mut clink_prefill = use_signal(|| Option::<ClinkPrefillAction>::None);
    #[cfg(feature = "bch")]
    let mut bch_prefill = use_signal(|| Option::<BchPrefillAction>::None);
    #[cfg(feature = "scruple")]
    let mut scruple_prefill = use_signal(|| Option::<ScruplePrefillAction>::None);

    // Hydrate frame-0 cached balances, CLINK connections, and BTC/BCH FX prices on mount.
    use_effect(move || {
        let _ = auth_store::AUTH_STATE.read().is_authenticated;
        wallet_balance_cache::load_for_current_account();
        clink_store::load_for_current_account();
        spawn(async move {
            crate::services::payments::btc_price::ensure_prices_fresh().await;
        });
    });

    // Auto-hydrate opted-in wallets when `/wallet` opens so Portfolio Overview displays
    // live balances (including NIP-60 Cashu proofs) without requiring a visit to each sub-route.
    let mut hydrated_session = use_signal(|| Option::<u64>::None);
    use_effect(move || {
        let auth_now = auth_store::AUTH_STATE.read().is_authenticated;
        let current_gen = auth_store::session_generation();
        if !auth_now {
            hydrated_session.set(None);
            return;
        }
        let client_ok = *nostr_client::CLIENT_INITIALIZED.read();
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let relays_ok = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        if !client_ok || !has_signer || !relays_ok {
            return;
        }
        if *hydrated_session.peek() == Some(current_gen) {
            return;
        }
        hydrated_session.set(Some(current_gen));

        #[cfg(feature = "cashu")]
        {
            if matches!(
                *crate::stores::cashu::WALLET_STATUS.peek(),
                crate::stores::cashu::WalletStatus::Uninitialized
            ) {
                spawn(async move {
                    match crate::stores::cashu::check_terms_accepted().await {
                        Ok(true) if auth_store::session_current(current_gen) => {
                            if let Err(e) = crate::stores::cashu::init_wallet().await {
                                log::warn!("WalletHub Cashu hydration failed: {e}");
                            }
                        }
                        Ok(_) => {}
                        Err(e) => {
                            log::warn!("WalletHub Cashu terms check failed: {e}");
                        }
                    }
                });
            }
        }

        #[cfg(feature = "spark")]
        {
            use crate::stores::spark::{SparkWalletStatus, SparkWalletStoreStoreExt, SPARK_WALLET};
            let spark_uninit =
                *SPARK_WALLET.resolve().status().peek() == SparkWalletStatus::Uninitialized;
            if spark_uninit
                && crate::stores::spark::check_terms_accepted()
                && crate::stores::spark::has_active_spark_key()
                && crate::stores::spark::has_effective_api_key()
            {
                spawn(async move {
                    if let Err(e) = crate::stores::spark::init_wallet().await {
                        log::warn!("WalletHub Spark hydration failed: {e}");
                    }
                });
            }
        }

        #[cfg(feature = "bch")]
        {
            use crate::stores::bch::{BchWalletStatus, BchWalletStoreStoreExt, BCH_WALLET};
            let bch_uninit = *BCH_WALLET.resolve().status().peek() == BchWalletStatus::Uninitialized;
            if bch_uninit
                && crate::stores::bch::check_terms_accepted()
                && *crate::stores::onboarding::FUNDS_KEY_READY.peek()
            {
                spawn(async move {
                    if let Err(e) = crate::stores::bch::init_wallet().await {
                        log::warn!("WalletHub BCH hydration failed: {e}");
                    }
                });
            }
        }

        #[cfg(feature = "scruple")]
        {
            use crate::stores::scruple::{
                ScrupleWalletStatus, ScrupleWalletStoreStoreExt, SCRUPLE_WALLET,
            };
            let scruple_uninit =
                *SCRUPLE_WALLET.resolve().status().peek() == ScrupleWalletStatus::Uninitialized;
            if scruple_uninit
                && crate::stores::scruple::check_terms_accepted()
                && crate::stores::scruple::has_root_24word_key()
            {
                spawn(async move {
                    if let Err(e) = crate::stores::scruple::init_wallet().await {
                        log::warn!("WalletHub Scruple hydration failed: {e}");
                    }
                });
            }
        }

        if nwc_store::is_connected() {
            spawn(async move {
                let _ = nwc_store::refresh_balance().await;
            });
        }
    });

    let mut navigate_hub = move |next_asset: WalletAssetTab, next_sub: Option<BitcoinSubWallet>| {
        active_asset.set(next_asset);
        let sub_val = next_sub.unwrap_or(BitcoinSubWallet::Overview);
        active_btc_sub.set(sub_val);
        let _ = crate::platform::storage::set_string(LAST_ASSET_STORAGE_KEY, next_asset.as_param());
        let _ = navigator.replace(crate::route_paths::wallet_hub(
            Some(next_asset.as_param()),
            if next_asset == WalletAssetTab::Bitcoin {
                sub_val.as_param()
            } else {
                None
            },
            None,
            None,
        ));
    };

    let navigate_tab = move |next_tab: Option<String>| {
        let cur_a = *active_asset.peek();
        let cur_s = *active_btc_sub.peek();
        let _ = navigator.replace(crate::route_paths::wallet_hub(
            Some(cur_a.as_param()),
            if cur_a == WalletAssetTab::Bitcoin {
                cur_s.as_param()
            } else {
                None
            },
            next_tab.as_deref(),
            None,
        ));
    };

    let clear_uri_query_param = move || {
        let cur_a = *active_asset.peek();
        let cur_s = *active_btc_sub.peek();
        let _ = navigator.replace(crate::route_paths::wallet_hub(
            Some(cur_a.as_param()),
            if cur_a == WalletAssetTab::Bitcoin {
                cur_s.as_param()
            } else {
                None
            },
            None,
            None,
        ));
    };

    let mut clear_scanned_nwc_uri = move || {
        let mut guard = scanned_nwc_uri.write();
        if let Some(ref mut secret) = *guard {
            secret.zeroize();
        }
        *guard = None;
    };

    let handle_universal_input = use_callback(move |parsed: UniversalWalletInput| match parsed {
        UniversalWalletInput::Clink(ClinkPointer::Offer(offer)) => {
            if let Ok(encoded) = offer.encode() {
                offer_sheet_bech32.set(encoded);
                offer_sheet_recipient.set(None);
                offer_sheet_open.set(true);
            }
            clear_uri_query_param();
        }
        UniversalWalletInput::Clink(ClinkPointer::Debit(debit)) => {
            if let Ok(encoded) = debit.encode() {
                add_debit_initial.set(Some(encoded));
                add_debit_modal_open.set(true);
            }
            clear_uri_query_param();
        }
        UniversalWalletInput::Clink(ClinkPointer::Manage(_)) => {
            navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Clink));
        }
        UniversalWalletInput::NwcConnectUri { uri } => {
            nwc_connect_error.set(None);
            nwc_connect_remember.set(true);
            {
                let mut guard = scanned_nwc_uri.write();
                if let Some(ref mut prev) = *guard {
                    prev.zeroize();
                }
                *guard = Some(uri);
            }
            nwc_modal_open.set(true);
            clear_uri_query_param();
        }
        #[cfg(feature = "cashu")]
        UniversalWalletInput::Cashu(ParsedCashuInput::Token { raw_token: tok }) => {
            cashu_prefill.set(Some(CashuPrefillAction::ClaimToken(tok)));
            navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Cashu));
        }
        #[cfg(feature = "cashu")]
        UniversalWalletInput::Cashu(ParsedCashuInput::PaymentRequest { raw_request: req }) => {
            cashu_prefill.set(Some(CashuPrefillAction::PayRequest(req)));
            navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Cashu));
        }
        #[cfg(feature = "cashu")]
        UniversalWalletInput::Cashu(ParsedCashuInput::UrFragment { raw_ur }) => {
            cashu_prefill.set(Some(CashuPrefillAction::ClaimToken(raw_ur)));
            navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Cashu));
        }
        UniversalWalletInput::Lightning(ParsedLightningInput::Bolt11 { invoice: inv })
        | UniversalWalletInput::Spark(ParsedSparkInput::Bolt11Invoice { invoice: inv }) => {
            let avail = current_btc_route_availability();
            let ordered = current_btc_spend_priority_rails();
            match route_bolt11_by_readiness(inv.clone(), avail, &ordered) {
                BtcDestinationRoute::SparkSend(val) => {
                    #[cfg(feature = "spark")]
                    {
                        spark_prefill.set(Some(SparkPrefillAction::SendTo(Some(val))));
                        navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Spark));
                    }
                    #[cfg(not(feature = "spark"))]
                    {
                        let _ = val;
                        navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Overview));
                    }
                }
                BtcDestinationRoute::NwcPayInvoice(val) => {
                    nwc_prefill.set(Some(NwcPrefillAction::PayInvoice(val)));
                    navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Nwc));
                }
                BtcDestinationRoute::CashuSendLightning(val) => {
                    #[cfg(feature = "cashu")]
                    {
                        cashu_prefill.set(Some(CashuPrefillAction::SendLightning(val)));
                        navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Cashu));
                    }
                    #[cfg(not(feature = "cashu"))]
                    {
                        let _ = val;
                        navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Overview));
                    }
                }
                BtcDestinationRoute::ClinkPayInvoice(val) => {
                    clink_prefill.set(Some(ClinkPrefillAction::PayInvoice(val)));
                    navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Clink));
                }
                _ => {
                    clink_prefill.set(Some(ClinkPrefillAction::PayInvoice(inv)));
                    navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Clink));
                }
            }
        }
        UniversalWalletInput::Lightning(ParsedLightningInput::Bolt12Offer { offer: val }) => {
            // Cashu NUT-25 (`CashuSendLightningModal`) natively supports BOLT12
            // offers (`lno1…`), whereas Spark does not.
            #[cfg(feature = "cashu")]
            {
                cashu_prefill.set(Some(CashuPrefillAction::SendLightning(val)));
                navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Cashu));
            }
            #[cfg(not(feature = "cashu"))]
            {
                let _ = val;
                navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Overview));
            }
        }
        UniversalWalletInput::BitcoinOnchain {
            raw,
            address,
            amount_sats,
            ..
        } => {
            let target = address.unwrap_or(raw);
            #[cfg(feature = "btc")]
            if crate::stores::btc::is_wallet_ready() || crate::stores::btc::has_accepted_terms() {
                btc_onchain_prefill.set(Some(BtcOnChainPrefillAction::Send {
                    target,
                    amount_sats,
                }));
                navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::OnChain));
                return;
            }
            #[cfg(feature = "spark")]
            {
                let _ = amount_sats;
                spark_prefill.set(Some(SparkPrefillAction::SendTo(Some(target))));
                navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Spark));
            }
            #[cfg(all(not(feature = "spark"), feature = "btc"))]
            {
                btc_onchain_prefill.set(Some(BtcOnChainPrefillAction::Send {
                    target,
                    amount_sats,
                }));
                navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::OnChain));
            }
            #[cfg(all(not(feature = "spark"), not(feature = "btc")))]
            {
                let _ = (target, amount_sats);
                navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Overview));
            }
        }
        UniversalWalletInput::Lightning(ParsedLightningInput::LightningAddress { address: val })
        | UniversalWalletInput::Lightning(ParsedLightningInput::Lnurl { lnurl: val })
        | UniversalWalletInput::Spark(ParsedSparkInput::LightningAddress { address: val })
        | UniversalWalletInput::Spark(ParsedSparkInput::Lnurl { lnurl: val }) => {
            let avail = current_btc_route_availability();
            let ordered = current_btc_spend_priority_rails();
            match route_lnurl_by_readiness(val.clone(), avail, &ordered) {
                BtcDestinationRoute::SparkSend(target) => {
                    #[cfg(feature = "spark")]
                    {
                        spark_prefill.set(Some(SparkPrefillAction::SendTo(Some(target))));
                        navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Spark));
                    }
                    #[cfg(not(feature = "spark"))]
                    {
                        let _ = target;
                        navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Overview));
                    }
                }
                BtcDestinationRoute::NwcPayInvoice(target) => {
                    nwc_prefill.set(Some(NwcPrefillAction::PayInvoice(target)));
                    navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Nwc));
                }
                BtcDestinationRoute::CashuSendLightning(target) => {
                    #[cfg(feature = "cashu")]
                    {
                        cashu_prefill.set(Some(CashuPrefillAction::SendLightning(target)));
                        navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Cashu));
                    }
                    #[cfg(not(feature = "cashu"))]
                    {
                        let _ = target;
                        navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Overview));
                    }
                }
                BtcDestinationRoute::ClinkPayInvoice(target) => {
                    clink_prefill.set(Some(ClinkPrefillAction::PayInvoice(target)));
                    navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Clink));
                }
                _ => {
                    toast.info(
                        "Connect a Lightning wallet".to_string(),
                        ToastOptions::new().description(
                            "Connect Spark, NWC, Cashu, or CLINK Debit to pay this Lightning Address or LNURL.",
                        ),
                    );
                    navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Overview));
                }
            }
        }
        UniversalWalletInput::Spark(ParsedSparkInput::SparkBech32m { raw: val, .. }) => {
            #[cfg(feature = "spark")]
            {
                spark_prefill.set(Some(SparkPrefillAction::SendTo(Some(val))));
                navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Spark));
            }
            #[cfg(not(feature = "spark"))]
            {
                let _ = val;
                navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Overview));
            }
        }
        UniversalWalletInput::Spark(ParsedSparkInput::BitcoinOnchain { raw: val }) => {
            #[cfg(feature = "btc")]
            if crate::stores::btc::is_wallet_ready() || crate::stores::btc::has_accepted_terms() {
                btc_onchain_prefill.set(Some(BtcOnChainPrefillAction::Send {
                    target: val,
                    amount_sats: None,
                }));
                navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::OnChain));
                return;
            }
            #[cfg(feature = "spark")]
            {
                spark_prefill.set(Some(SparkPrefillAction::SendTo(Some(val))));
                navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Spark));
            }
            #[cfg(all(not(feature = "spark"), feature = "btc"))]
            {
                btc_onchain_prefill.set(Some(BtcOnChainPrefillAction::Send {
                    target: val,
                    amount_sats: None,
                }));
                navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::OnChain));
            }
            #[cfg(all(not(feature = "spark"), not(feature = "btc")))]
            {
                let _ = val;
                navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Overview));
            }
        }
        UniversalWalletInput::BitcoinUnified(bip) => {
            if let Some(inv) = bip.lightning {
                let avail = current_btc_route_availability();
                let ordered = current_btc_spend_priority_rails();
                match route_bolt11_by_readiness(inv.clone(), avail, &ordered) {
                    BtcDestinationRoute::SparkSend(target) => {
                        #[cfg(feature = "spark")]
                        {
                            spark_prefill.set(Some(SparkPrefillAction::SendTo(Some(target))));
                            navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Spark));
                            return;
                        }
                        #[cfg(not(feature = "spark"))]
                        {
                            let _ = target;
                        }
                    }
                    BtcDestinationRoute::NwcPayInvoice(target) => {
                        nwc_prefill.set(Some(NwcPrefillAction::PayInvoice(target)));
                        navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Nwc));
                        return;
                    }
                    BtcDestinationRoute::CashuSendLightning(target) => {
                        #[cfg(feature = "cashu")]
                        {
                            cashu_prefill.set(Some(CashuPrefillAction::SendLightning(target)));
                            navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Cashu));
                            return;
                        }
                        #[cfg(not(feature = "cashu"))]
                        {
                            let _ = target;
                        }
                    }
                    BtcDestinationRoute::ClinkPayInvoice(target) => {
                        clink_prefill.set(Some(ClinkPrefillAction::PayInvoice(target)));
                        navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Clink));
                        return;
                    }
                    _ => {
                        #[cfg(feature = "spark")]
                        {
                            spark_prefill.set(Some(SparkPrefillAction::SendTo(Some(inv))));
                            navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Spark));
                            return;
                        }
                        #[cfg(not(feature = "spark"))]
                        {
                            clink_prefill.set(Some(ClinkPrefillAction::PayInvoice(inv)));
                            navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Clink));
                            return;
                        }
                    }
                }
            }
            if let Some(offer) = bip.bolt12_offer {
                #[cfg(feature = "cashu")]
                {
                    cashu_prefill.set(Some(CashuPrefillAction::SendLightning(offer)));
                    navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Cashu));
                    return;
                }
                #[cfg(not(feature = "cashu"))]
                {
                    let _ = offer;
                }
            }
            let target = bip.onchain_address.unwrap_or(bip.raw);
            #[cfg(feature = "btc")]
            if crate::stores::btc::is_wallet_ready() || crate::stores::btc::has_accepted_terms() {
                btc_onchain_prefill.set(Some(BtcOnChainPrefillAction::Send {
                    target,
                    amount_sats: bip.amount_sats,
                }));
                navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::OnChain));
                return;
            }
            #[cfg(feature = "spark")]
            {
                spark_prefill.set(Some(SparkPrefillAction::SendTo(Some(target))));
                navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Spark));
            }
            #[cfg(all(not(feature = "spark"), feature = "btc"))]
            {
                btc_onchain_prefill.set(Some(BtcOnChainPrefillAction::Send {
                    target,
                    amount_sats: bip.amount_sats,
                }));
                navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::OnChain));
            }
            #[cfg(all(not(feature = "spark"), not(feature = "btc")))]
            {
                let _ = target;
                navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Overview));
            }
        }
        #[cfg(feature = "bch")]
        UniversalWalletInput::BitcoinCash(parsed_bch) => {
            use nostrblue_protocol::bch_uri::ParsedBchInput;
            match parsed_bch {
                ParsedBchInput::PaymentRequest {
                    address,
                    amount_sats,
                    message,
                    ..
                } => {
                    bch_prefill.set(Some(BchPrefillAction::Send {
                        address: Some(address),
                        amount_sats,
                        memo: message,
                    }));
                }
                ParsedBchInput::WifPrivateKey {
                    wif, from_stamp_qr, ..
                } => {
                    bch_prefill.set(Some(BchPrefillAction::SweepWif {
                        wif,
                        from_stamp_qr,
                    }));
                }
            }
            navigate_hub(WalletAssetTab::Bch, None);
        }
        #[cfg(feature = "scruple")]
        UniversalWalletInput::Scruple(parsed_scruple) => {
            use nostrblue_protocol::scruple_uri::ParsedScrupleInput;
            match parsed_scruple {
                ParsedScrupleInput::EcashToken { raw_token } => {
                    scruple_prefill.set(Some(ScruplePrefillAction::ReceiveEcashToken(raw_token)));
                }
                ParsedScrupleInput::EcashPaymentRequest {
                    fed_id,
                    amount_grains,
                    mint_url,
                    memo,
                } => {
                    scruple_prefill.set(Some(ScruplePrefillAction::PayEcashRequest {
                        fed_id,
                        amount_grains,
                        mint_url,
                        memo,
                    }));
                }
                ParsedScrupleInput::L1PaymentRequest {
                    address,
                    amount_grains,
                    memo,
                } => {
                    scruple_prefill.set(Some(ScruplePrefillAction::PayL1Request {
                        address,
                        amount_grains,
                        memo,
                    }));
                }
                ParsedScrupleInput::ScruplePayCheckoutUrl {
                    origin,
                    invoice_id,
                    raw_url,
                } => {
                    scruple_prefill.set(Some(ScruplePrefillAction::OpenScruplePayCheckout {
                        origin,
                        invoice_id,
                        raw_url,
                    }));
                }
                ParsedScrupleInput::MintGatewayUrl { url } => {
                    scruple_prefill.set(Some(ScruplePrefillAction::JoinMintUrl(url)));
                }
            }
            navigate_hub(WalletAssetTab::Scruple, None);
        }
        #[cfg(feature = "scruple")]
        UniversalWalletInput::ScrupleMultisigQr { raw_payload, kind } => {
            scruple_prefill.set(Some(ScruplePrefillAction::HandleMultisigQr {
                raw_payload,
                kind,
            }));
            navigate_hub(WalletAssetTab::Scruple, None);
        }
        #[cfg(feature = "scruple")]
        UniversalWalletInput::ScrupleSubSeedToken { raw_token, .. } => {
            scruple_prefill.set(Some(ScruplePrefillAction::ImportSubSeedToken {
                raw_token,
            }));
            navigate_hub(WalletAssetTab::Scruple, None);
        }
        UniversalWalletInput::NostrRecipient { pubkey_hex, .. } => {
            clear_uri_query_param();
            let stamp = recipient_lookup_guard.bump();
            let session_gen = auth_store::session_generation();
            let toast_api = toast;
            spawn(async move {
                match crate::stores::profiles::fetch_profile(pubkey_hex.clone()).await {
                    Ok(profile) => {
                        if recipient_lookup_guard.is_stale(stamp)
                            || !auth_store::session_current(session_gen)
                        {
                            return;
                        }
                        if let Some(offer) = profile
                            .clink_offer
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            offer_sheet_bech32.set(offer.to_string());
                            offer_sheet_recipient.set(Some(pubkey_hex));
                            offer_sheet_open.set(true);
                            return;
                        }
                        if let Some(ln_target) = profile
                            .lud16
                            .as_deref()
                            .or(profile.lud06.as_deref())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            let avail = current_btc_route_availability();
                            let ordered = current_btc_spend_priority_rails();
                            match route_lnurl_by_readiness(ln_target.to_string(), avail, &ordered) {
                                BtcDestinationRoute::SparkSend(target) => {
                                    #[cfg(feature = "spark")]
                                    {
                                        spark_prefill
                                            .set(Some(SparkPrefillAction::SendTo(Some(target))));
                                        navigate_hub(
                                            WalletAssetTab::Bitcoin,
                                            Some(BitcoinSubWallet::Spark),
                                        );
                                        return;
                                    }
                                    #[cfg(not(feature = "spark"))]
                                    {
                                        let _ = target;
                                    }
                                }
                                BtcDestinationRoute::NwcPayInvoice(target) => {
                                    nwc_prefill.set(Some(NwcPrefillAction::PayInvoice(target)));
                                    navigate_hub(
                                        WalletAssetTab::Bitcoin,
                                        Some(BitcoinSubWallet::Nwc),
                                    );
                                    return;
                                }
                                BtcDestinationRoute::CashuSendLightning(target) => {
                                    #[cfg(feature = "cashu")]
                                    {
                                        cashu_prefill
                                            .set(Some(CashuPrefillAction::SendLightning(target)));
                                        navigate_hub(
                                            WalletAssetTab::Bitcoin,
                                            Some(BitcoinSubWallet::Cashu),
                                        );
                                        return;
                                    }
                                    #[cfg(not(feature = "cashu"))]
                                    {
                                        let _ = target;
                                    }
                                }
                                BtcDestinationRoute::ClinkPayInvoice(target) => {
                                    clink_prefill
                                        .set(Some(ClinkPrefillAction::PayInvoice(target)));
                                    navigate_hub(
                                        WalletAssetTab::Bitcoin,
                                        Some(BitcoinSubWallet::Clink),
                                    );
                                    return;
                                }
                                _ => {}
                            }
                        }
                        #[cfg(feature = "bch")]
                        if let Some(bch_addr) = profile
                            .bch_address
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            bch_prefill.set(Some(BchPrefillAction::Send {
                                address: Some(bch_addr.to_string()),
                                amount_sats: None,
                                memo: None,
                            }));
                            navigate_hub(WalletAssetTab::Bch, None);
                            return;
                        }
                        toast_api.info(
                            "No payment address found".to_string(),
                            ToastOptions::new().description(
                                "This Nostr contact has no CLINK, Lightning, or BCH address on their profile.",
                            ),
                        );
                    }
                    Err(e) => {
                        if recipient_lookup_guard.is_stale(stamp)
                            || !auth_store::session_current(session_gen)
                        {
                            return;
                        }
                        toast_api.error(
                            "Could not load Nostr contact".to_string(),
                            ToastOptions::new().description(e),
                        );
                    }
                }
            });
        }
        #[allow(unreachable_patterns)]
        _ => {}
    });

    // Route incoming `?uri=` deep links strictly inside `use_effect` (never in
    // the render body!) so `INITIAL_RAW_QUERY_PARAMS` is consumed at most once
    // per navigation and re-renders never clobber multi-param deep links with
    // a truncated router `uri` prop.
    use_effect(use_reactive((&uri,), move |(uri_prop,)| {
        let Some(raw) = nostrblue_core::stores::ui::resolve_router_query_param(
            &["/wallet", "/scruplewallet"],
            "uri",
            uri_prop,
        )
        .filter(|s| !s.trim().is_empty()) else {
            return;
        };
        if last_handled_uri.peek().as_deref() == Some(raw.as_str()) {
            return;
        }
        last_handled_uri.set(Some(raw.clone()));
        if let Ok(classified) = nostrblue_protocol::wallet_uri::classify_universal_input(&raw) {
            handle_universal_input.call(classified);
        } else {
            #[cfg(feature = "btc")]
            if let Ok(parsed_btc) = crate::stores::btc::parse_btc_onchain_send_input(&raw) {
                btc_onchain_prefill.set(Some(BtcOnChainPrefillAction::Send {
                    target: parsed_btc.address,
                    amount_sats: parsed_btc.amount_sats,
                }));
                navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::OnChain));
                clear_uri_query_param();
                return;
            }
            #[cfg(feature = "scruple")]
            if *active_asset.peek() == WalletAssetTab::Scruple {
                scruple_deep_uri.set(Some(raw));
                clear_uri_query_param();
            }
        }
    }));

    let hide_balances = is_balance_hidden();
    let cur_asset = *active_asset.read();
    let cur_btc_sub = *active_btc_sub.read();

    let switcher_tabs: Vec<WalletAssetTab> = {
        let mut t = vec![WalletAssetTab::Overview, WalletAssetTab::Bitcoin];
        #[cfg(feature = "bch")]
        t.push(WalletAssetTab::Bch);
        #[cfg(feature = "scruple")]
        t.push(WalletAssetTab::Scruple);
        t
    };

    rsx! {
        div { class: "min-h-dynamic-screen bg-background pb-mobile-shell sm:pb-safe-player",
            // ── Frosted 52px Sticky Header ──
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
                div { class: "h-[52px] max-w-4xl mx-auto px-3 sm:px-4 flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2 min-w-0",
                        div { class: "lg:hidden shrink-0",
                            MobileMenuAvatarTrigger {}
                        }
                        div { class: "w-7 h-7 rounded-full bg-primary/12 text-primary flex items-center justify-center shrink-0",
                            WalletIcon { class: "w-4 h-4".to_string() }
                        }
                        h1 { class: "text-base sm:text-lg font-bold tracking-tight text-foreground truncate",
                            {tr("nav.wallet_hub")}
                        }
                    }

                    div { class: "flex items-center gap-1.5 shrink-0",
                        // Privacy Eye balance toggle
                        button {
                            r#type: "button",
                            aria_label: if hide_balances { "Show wallet balances" } else { "Hide wallet balances" },
                            title: if hide_balances { "Show balances" } else { "Hide balances" },
                            class: "p-2 rounded-full border border-border/80 bg-card hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                            onclick: move |_| {
                                let next = !hide_balances;
                                spawn(async move {
                                    settings_store::set_hide_wallet_balances(next).await;
                                });
                            },
                            if hide_balances {
                                EyeOffIcon { class: "w-4 h-4".to_string() }
                            } else {
                                EyeIcon { class: "w-4 h-4".to_string() }
                            }
                        }

                        // Universal QR Scanner
                        button {
                            r#type: "button",
                            aria_label: "Scan universal wallet QR code",
                            title: "Universal QR Scanner",
                            class: "p-2 rounded-full border border-border/80 bg-card hover:bg-accent text-primary transition cursor-pointer",
                            onclick: move |_| qr_modal_open.set(true),
                            QrCodeIcon { class: "w-4 h-4".to_string() }
                        }

                        // Sync all active wallets
                        button {
                            r#type: "button",
                            aria_label: "Sync active wallets",
                            title: tr("common.refresh"),
                            disabled: *refreshing.read(),
                            class: "p-2 rounded-full border border-border/80 bg-card hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer disabled:opacity-50",
                            onclick: move |_| {
                                refreshing.set(true);
                                spawn(async move {
                                    crate::services::payments::btc_price::ensure_prices_fresh().await;
                                    #[cfg(feature = "btc")]
                                    if crate::stores::btc::has_accepted_terms() {
                                        let _ = crate::stores::btc::sync_wallet().await;
                                    }
                                    #[cfg(feature = "spark")]
                                    if crate::stores::spark::is_wallet_ready() {
                                        let _ = crate::stores::spark::sync_wallet().await;
                                    } else if crate::stores::spark::check_terms_accepted()
                                        && crate::stores::spark::has_active_spark_key()
                                        && crate::stores::spark::has_effective_api_key()
                                    {
                                        let _ = crate::stores::spark::init_wallet().await;
                                    }
                                    #[cfg(feature = "cashu")]
                                    {
                                        let cashu_status =
                                            crate::stores::cashu::WALLET_STATUS.peek().clone();
                                        if matches!(
                                            cashu_status,
                                            crate::stores::cashu::WalletStatus::Ready
                                        ) {
                                            let _ = crate::stores::cashu::refresh_wallet().await;
                                        } else if matches!(
                                            cashu_status,
                                            crate::stores::cashu::WalletStatus::Uninitialized
                                                | crate::stores::cashu::WalletStatus::Error(_)
                                        ) && matches!(
                                            crate::stores::cashu::check_terms_accepted().await,
                                            Ok(true)
                                        ) {
                                            let _ = crate::stores::cashu::init_wallet().await;
                                        }
                                    }
                                    if nwc_store::is_connected() {
                                        let _ = nwc_store::refresh_balance().await;
                                    }
                                    #[cfg(feature = "bch")]
                                    {
                                        use crate::stores::bch::{
                                            BchWalletStatus, BchWalletStoreStoreExt, BCH_WALLET,
                                        };
                                        let bch_st = BCH_WALLET.resolve().status().peek().clone();
                                        if bch_st == BchWalletStatus::Ready {
                                            let _ = crate::stores::bch::sync_wallet().await;
                                        } else if matches!(
                                            bch_st,
                                            BchWalletStatus::Uninitialized | BchWalletStatus::Error(_)
                                        ) && crate::stores::bch::check_terms_accepted()
                                            && *crate::stores::onboarding::FUNDS_KEY_READY.peek()
                                        {
                                            let _ = crate::stores::bch::init_wallet().await;
                                        }
                                    }
                                    #[cfg(feature = "scruple")]
                                    {
                                        use crate::stores::scruple::{
                                            ScrupleWalletStatus, ScrupleWalletStoreStoreExt,
                                            SCRUPLE_WALLET,
                                        };
                                        let scr_st =
                                            SCRUPLE_WALLET.resolve().status().peek().clone();
                                        if scr_st == ScrupleWalletStatus::Ready {
                                            let _ = crate::stores::scruple::sync_all().await;
                                        } else if matches!(
                                            scr_st,
                                            ScrupleWalletStatus::Uninitialized
                                                | ScrupleWalletStatus::Error(_)
                                        ) && crate::stores::scruple::check_terms_accepted()
                                            && crate::stores::scruple::has_root_24word_key()
                                        {
                                            let _ = crate::stores::scruple::init_wallet().await;
                                        }
                                    }
                                    refreshing.set(false);
                                });
                            },
                            RefreshIcon {
                                class: if *refreshing.read() {
                                    "w-4 h-4 animate-spin".to_string()
                                } else {
                                    "w-4 h-4".to_string()
                                },
                            }
                        }

                        // Add / Connect Wallet
                        button {
                            r#type: "button",
                            aria_label: tr("wallets.add_wallet"),
                            title: tr("wallets.add_wallet"),
                            class: "p-2 rounded-full border border-border/80 bg-card hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                            onclick: move |_| add_sheet_open.set(true),
                            PlusIcon { class: "w-4 h-4".to_string() }
                        }

                        // Payments Settings
                        Link {
                            to: crate::route_paths::settings_payments(),
                            class: "inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-full border border-border/80 bg-card hover:bg-accent text-xs font-medium text-muted-foreground hover:text-foreground transition",
                            title: "Payments & Wallets Settings",
                            SettingsIcon { class: "w-3.5 h-3.5".to_string() }
                            span { class: "hidden sm:inline", {tr("nav.settings")} }
                        }

                        PublishQueueIndicator {}
                    }
                }

                // ── Persistent Currency Switcher Bar ──
                div { class: "border-t border-border/50 bg-background/80",
                    nav {
                        class: "max-w-4xl mx-auto px-3 sm:px-4 flex items-center gap-1.5 overflow-x-auto py-2",
                        role: "tablist",
                        aria_label: "Wallet currencies",
                        for item in switcher_tabs {
                            {
                                let selected = cur_asset == item;
                                rsx! {
                                    button {
                                        key: "{item.as_param()}",
                                        r#type: "button",
                                        role: "tab",
                                        "aria-selected": selected,
                                        class: if selected {
                                            "px-3.5 py-1.5 rounded-full bg-primary text-primary-foreground text-xs font-semibold transition whitespace-nowrap cursor-pointer"
                                        } else {
                                            "px-3.5 py-1.5 rounded-full border border-border bg-card hover:bg-accent text-xs font-medium text-muted-foreground hover:text-foreground transition whitespace-nowrap cursor-pointer"
                                        },
                                        onclick: move |_| navigate_hub(item, None),
                                        {item.display_label()}
                                    }
                                }
                            }
                        }
                    }
                }
            }

            main { class: "max-w-4xl mx-auto px-3 sm:px-4 py-5",
                match cur_asset {
                    WalletAssetTab::Overview => rsx! {
                        PortfolioOverview {
                            on_select_asset: move |(a, sub)| navigate_hub(a, sub),
                            on_open_add_wallet: move |_| add_sheet_open.set(true),
                        }
                    },
                    WalletAssetTab::Bitcoin => rsx! {
                        BitcoinHub {
                            sub_wallet: cur_btc_sub,
                            tab: tab.clone(),
                            on_select_sub: move |sub| navigate_hub(WalletAssetTab::Bitcoin, Some(sub)),
                            on_tab_change: navigate_tab,
                            on_open_qr: move |_| qr_modal_open.set(true),
                            prefills: BitcoinPrefillChannels {
                                #[cfg(feature = "btc")]
                                onchain: btc_onchain_prefill,
                                #[cfg(feature = "spark")]
                                spark: spark_prefill,
                                #[cfg(feature = "cashu")]
                                cashu: cashu_prefill,
                                nwc: nwc_prefill,
                                clink: clink_prefill,
                            },
                        }
                    },
                    #[cfg(feature = "bch")]
                    WalletAssetTab::Bch => rsx! {
                        BchWalletWorkspace {
                            initial_tab: tab.clone(),
                            external_prefill: Some(bch_prefill),
                            on_tab_change: navigate_tab,
                        }
                    },
                    #[cfg(feature = "scruple")]
                    WalletAssetTab::Scruple => rsx! {
                        ScrupleWalletWorkspace {
                            initial_tab: tab.clone(),
                            uri: scruple_deep_uri.read().clone(),
                            external_prefill: Some(scruple_prefill),
                            on_tab_change: navigate_tab,
                        }
                    },
                }
            }

            UniversalWalletQrModal {
                open: qr_modal_open,
                on_close: move |_| qr_modal_open.set(false),
                on_routed: handle_universal_input,
            }

            AddWalletSheet {
                open: add_sheet_open,
                on_close: move |_| add_sheet_open.set(false),
                on_select: move |action| match action {
                    #[cfg(feature = "btc")]
                    AddWalletAction::OpenBtcOnChain => {
                        navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::OnChain));
                    }
                    AddWalletAction::OpenSpark => {
                        #[cfg(feature = "spark")]
                        navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Spark));
                    }
                    AddWalletAction::OpenCashu => {
                        #[cfg(feature = "cashu")]
                        navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Cashu));
                    }
                    AddWalletAction::OpenNwc => {
                        navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Nwc));
                    }
                    AddWalletAction::ConnectClinkDebit => {
                        add_debit_initial.set(None);
                        add_debit_modal_open.set(true);
                    }
                    AddWalletAction::OpenBch => {
                        #[cfg(feature = "bch")]
                        navigate_hub(WalletAssetTab::Bch, None);
                    }
                    AddWalletAction::OpenScruple => {
                        #[cfg(feature = "scruple")]
                        navigate_hub(WalletAssetTab::Scruple, None);
                    }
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

            AddClinkDebitModal {
                open: add_debit_modal_open,
                initial_pointer: add_debit_initial.read().clone(),
                on_close: move |_| add_debit_modal_open.set(false),
                on_added: move |_| {
                    navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Clink));
                },
            }

            if let Some(pending_uri) = scanned_nwc_uri.read().clone() {
                {
                    use std::str::FromStr;
                    let pending_uri = Zeroizing::new(pending_uri);
                    let parsed_nwc =
                        nostr::nips::nip47::NostrWalletConnectUri::from_str(pending_uri.trim())
                            .ok();
                    let already_connected = nwc_store::is_connected();
                    let uri_to_connect = pending_uri;
                    rsx! {
                        Modal {
                            open: nwc_modal_open,
                            size: ModalSize::Md,
                            on_close: move |_| {
                                if !*nwc_connecting.peek() {
                                    nwc_modal_open.set(false);
                                    clear_scanned_nwc_uri();
                                    nwc_connect_error.set(None);
                                }
                            },
                            div { class: "px-5 py-4 border-b border-border flex items-center justify-between",
                                DialogTitle { class: "text-base font-bold text-foreground",
                                    "Connect Nostr Wallet Connect (NWC)"
                                }
                                button {
                                    r#type: "button",
                                    aria_label: "Close NWC connect modal",
                                    disabled: *nwc_connecting.read(),
                                    class: "p-1.5 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent cursor-pointer disabled:opacity-50",
                                    onclick: move |_| {
                                        nwc_modal_open.set(false);
                                        clear_scanned_nwc_uri();
                                        nwc_connect_error.set(None);
                                    },
                                    XIcon { class: "w-4 h-4".to_string() }
                                }
                            }
                            div { class: "p-5 space-y-4 text-xs",
                                if already_connected {
                                    div { class: "rounded-xl border border-amber-500/40 bg-amber-500/10 p-3 flex items-start gap-2 text-amber-800 dark:text-amber-200",
                                        AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                                        span {
                                            "Connecting this NWC URI will replace your currently connected NWC wallet."
                                        }
                                    }
                                }
                                if let Some(ref info) = parsed_nwc {
                                    div { class: "rounded-xl border border-border bg-card p-3.5 space-y-1.5",
                                        div { class: "flex items-center justify-between gap-2",
                                            span { class: "text-muted-foreground", "Wallet Service" }
                                            span { class: "font-mono text-foreground",
                                                "{truncate_middle(&info.public_key.to_hex(), 10, 8)}"
                                            }
                                        }
                                        div { class: "flex items-center justify-between gap-2",
                                            span { class: "text-muted-foreground", "Relays" }
                                            span { class: "text-foreground", "{info.relays.len()} relay(s)" }
                                        }
                                        if let Some(ref lud16) = info.lud16 {
                                            div { class: "flex items-center justify-between gap-2",
                                                span { class: "text-muted-foreground", "Lightning Address" }
                                                span { class: "font-mono text-foreground truncate", "{lud16}" }
                                            }
                                        }
                                    }
                                } else {
                                    div { class: "rounded-xl border border-destructive/35 bg-destructive/10 p-3 text-destructive",
                                        "The scanned NWC URI appears malformed and cannot be parsed."
                                    }
                                }

                                label { class: "flex items-center gap-2 text-foreground cursor-pointer select-none",
                                    input {
                                        r#type: "checkbox",
                                        checked: *nwc_connect_remember.read(),
                                        disabled: *nwc_connecting.read(),
                                        onchange: move |evt| nwc_connect_remember.set(evt.checked()),
                                    }
                                    span { "Remember wallet connection securely on this device" }
                                }

                                if let Some(ref err) = *nwc_connect_error.read() {
                                    div { class: "rounded-xl border border-destructive/35 bg-destructive/10 p-3 text-destructive",
                                        "{err}"
                                    }
                                }

                                div { class: "flex items-center justify-end gap-2 pt-1",
                                    button {
                                        r#type: "button",
                                        disabled: *nwc_connecting.read(),
                                        class: "px-4 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground cursor-pointer disabled:opacity-50",
                                        onclick: move |_| {
                                            nwc_modal_open.set(false);
                                            clear_scanned_nwc_uri();
                                            nwc_connect_error.set(None);
                                        },
                                        {tr("common.cancel")}
                                    }
                                    button {
                                        r#type: "button",
                                        disabled: *nwc_connecting.read() || parsed_nwc.is_none(),
                                        class: "px-4 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 cursor-pointer disabled:opacity-50",
                                        onclick: move |_| {
                                            let uri = Zeroizing::new((*uri_to_connect).clone());
                                            let remember = *nwc_connect_remember.peek();
                                            nwc_connecting.set(true);
                                            nwc_connect_error.set(None);
                                            spawn(async move {
                                                match nwc_store::connect_nwc(&uri, remember).await {
                                                    Ok(()) => {
                                                        nwc_modal_open.set(false);
                                                        clear_scanned_nwc_uri();
                                                        navigate_hub(
                                                            WalletAssetTab::Bitcoin,
                                                            Some(BitcoinSubWallet::Nwc),
                                                        );
                                                    }
                                                    Err(e) => {
                                                        nwc_connect_error.set(Some(e));
                                                    }
                                                }
                                                nwc_connecting.set(false);
                                            });
                                        },
                                        if *nwc_connecting.read() { "Connecting…" } else { "Connect Wallet" }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

fn current_btc_route_availability() -> BtcRouteAvailability {
    BtcRouteAvailability {
        btc_onchain_enabled: cfg!(feature = "btc"),
        #[cfg(feature = "btc")]
        btc_onchain_ready: crate::stores::btc::is_wallet_ready(),
        #[cfg(not(feature = "btc"))]
        btc_onchain_ready: false,
        spark_enabled: cfg!(feature = "spark"),
        #[cfg(feature = "spark")]
        spark_ready: crate::stores::spark::is_wallet_ready(),
        #[cfg(not(feature = "spark"))]
        spark_ready: false,
        nwc_connected: nwc_store::NWC_CLIENT.peek().is_some(),
        cashu_enabled: cfg!(feature = "cashu"),
        #[cfg(feature = "cashu")]
        cashu_ready: matches!(
            *crate::stores::cashu::WALLET_STATUS.peek(),
            crate::stores::cashu::WalletStatus::Ready
                | crate::stores::cashu::WalletStatus::Recovering
        ),
        #[cfg(not(feature = "cashu"))]
        cashu_ready: false,
        clink_active: clink_store::has_active_debit(),
    }
}
