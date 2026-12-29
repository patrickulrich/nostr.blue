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

use add_wallet_sheet::{AddWalletAction, AddWalletSheet};
use btc_hub::{BitcoinHub, BitcoinPrefillChannels, BitcoinSubWallet};
use portfolio::PortfolioOverview;
use qr_modal::UniversalWalletQrModal;

#[cfg(feature = "bch")]
use crate::components::bch::{BchPrefillAction, BchWalletWorkspace};
#[cfg(feature = "cashu")]
use crate::components::cashu::CashuPrefillAction;
use crate::components::clink::{AddClinkDebitModal, ClinkOfferPaySheet, ClinkPrefillAction};
use crate::components::icons::{
    EyeIcon, EyeOffIcon, PlusIcon, QrCodeIcon, RefreshIcon, SettingsIcon, WalletIcon,
};
use crate::components::nwc::NwcPrefillAction;
#[cfg(feature = "scruple")]
use crate::components::scruple::{ScruplePrefillAction, ScrupleWalletWorkspace};
#[cfg(feature = "spark")]
use crate::components::spark::SparkPrefillAction;
use crate::components::wallet_shared::is_balance_hidden;
use crate::components::PublishQueueIndicator;
use crate::routes::sidebar::MobileMenuAvatarTrigger;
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
    let mut add_debit_modal_open = use_signal(|| false);
    let mut add_debit_initial = use_signal(|| Option::<String>::None);
    let mut last_handled_uri = use_signal(|| Option::<String>::None);
    #[cfg(feature = "scruple")]
    let mut scruple_deep_uri = use_signal(|| Option::<String>::None);

    // Per-workspace prefill channels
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
                && *crate::stores::onboarding::FUNDS_SCHEMA_VERSION.peek()
                    >= crate::stores::onboarding::FUNDS_SCHEMA_V3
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

    let handle_universal_input = use_callback(move |parsed: UniversalWalletInput| match parsed {
        UniversalWalletInput::Clink(ClinkPointer::Offer(offer)) => {
            if let Ok(encoded) = offer.encode() {
                offer_sheet_bech32.set(encoded);
                offer_sheet_open.set(true);
            }
        }
        UniversalWalletInput::Clink(ClinkPointer::Debit(debit)) => {
            if let Ok(encoded) = debit.encode() {
                add_debit_initial.set(Some(encoded));
                add_debit_modal_open.set(true);
            }
        }
        UniversalWalletInput::Clink(ClinkPointer::Manage(_)) => {
            navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Clink));
        }
        UniversalWalletInput::NwcConnectUri { .. } => {
            navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Nwc));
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
            #[cfg(feature = "spark")]
            if crate::stores::spark::is_wallet_ready() {
                spark_prefill.set(Some(SparkPrefillAction::SendTo(Some(inv))));
                navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Spark));
                return;
            }
            if nwc_store::is_connected() {
                nwc_prefill.set(Some(NwcPrefillAction::PayInvoice(inv)));
                navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Nwc));
                return;
            }
            #[cfg(feature = "cashu")]
            if matches!(
                *crate::stores::cashu::WALLET_STATUS.peek(),
                crate::stores::cashu::WalletStatus::Ready
            ) {
                cashu_prefill.set(Some(CashuPrefillAction::SendLightning(inv)));
                navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Cashu));
                return;
            }
            clink_prefill.set(Some(ClinkPrefillAction::PayInvoice(inv)));
            navigate_hub(WalletAssetTab::Bitcoin, Some(BitcoinSubWallet::Clink));
        }
        UniversalWalletInput::Lightning(ParsedLightningInput::LightningAddress { address: val })
        | UniversalWalletInput::Lightning(ParsedLightningInput::Lnurl { lnurl: val })
        | UniversalWalletInput::Lightning(ParsedLightningInput::Bolt12Offer { offer: val })
        | UniversalWalletInput::Spark(ParsedSparkInput::SparkBech32m { raw: val, .. })
        | UniversalWalletInput::Spark(ParsedSparkInput::LightningAddress { address: val })
        | UniversalWalletInput::Spark(ParsedSparkInput::Lnurl { lnurl: val })
        | UniversalWalletInput::Spark(ParsedSparkInput::BitcoinOnchain { raw: val })
        | UniversalWalletInput::BitcoinOnchain { raw: val, .. } => {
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
        UniversalWalletInput::BitcoinUnified(bip) => {
            let target = bip.lightning.or(bip.onchain_address).unwrap_or(bip.raw);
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
        _ => {}
    });

    // Route incoming `?uri=` deep links once per distinct URI string (recovering
    // cold-boot raw query params or `b64u:` encoded multi-param URIs intact).
    let incoming_uri = nostrblue_core::stores::ui::resolve_router_query_param(
        &["/wallet", "/scruplewallet"],
        "uri",
        uri,
    )
    .filter(|s| !s.trim().is_empty());
    use_effect(use_reactive((&incoming_uri,), move |(maybe_uri,)| {
        let Some(raw) = maybe_uri else {
            return;
        };
        if last_handled_uri.peek().as_deref() == Some(raw.as_str()) {
            return;
        }
        last_handled_uri.set(Some(raw.clone()));
        if let Ok(classified) = nostrblue_protocol::wallet_uri::classify_universal_input(&raw) {
            handle_universal_input.call(classified);
        } else {
            #[cfg(feature = "scruple")]
            if *active_asset.peek() == WalletAssetTab::Scruple {
                scruple_deep_uri.set(Some(raw));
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
                            "Wallet"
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
                            title: "Sync wallets",
                            disabled: *refreshing.read(),
                            class: "p-2 rounded-full border border-border/80 bg-card hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer disabled:opacity-50",
                            onclick: move |_| {
                                refreshing.set(true);
                                spawn(async move {
                                    crate::services::payments::btc_price::ensure_prices_fresh().await;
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
                                            && *crate::stores::onboarding::FUNDS_SCHEMA_VERSION
                                                .peek()
                                                >= crate::stores::onboarding::FUNDS_SCHEMA_V3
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
                            aria_label: "Add or connect wallet",
                            title: "Add / Connect Wallet",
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
                            span { class: "hidden sm:inline", "Settings" }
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
                                        "{item.label()}"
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
        }
    }
}
