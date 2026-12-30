//! Embeddable chrome-free Cashu eCash (`NIP-60/61`) wallet workspace for `/wallet`.
//!
//! Shares the exact same singleton `WALLET_TOKENS`, `WALLET_HISTORY`, `WALLET_STATE`,
//! `WALLET_BALANCES`, and CDK worker as standalone `/cashuwallet`, presented in the
//! unified 4-tab layout (`Home | Send & Receive | Activity | Settings`).

use dioxus::prelude::*;
use nostrblue_protocol::cashu_types::format_cashu_amount;
use nostrblue_protocol::nip99_commerce::format_sats_exact;

use crate::components::cashu::{
    CashuAddMintModal, CashuCreateRequestModal, CashuMintDiscoveryModal, CashuOnchainModal,
    CashuOptimizeModal, CashuPayRequestModal, CashuReceiveLightningModal, CashuReceiveModal,
    CashuSendLightningModal, CashuSendModal, CashuSetupWizard, CashuTransferModal,
    LegacyWalletUpgradeBanner, NutzapBadge, NutzapInbox, NutzapSettingsModal,
    WalletHealthIndicator, WalletHealthModal,
};
use crate::components::icons::{
    AlertTriangleIcon, ArrowsExchangeIcon, BoltIcon, CompassIcon, CopyIcon, DownloadIcon, KeyIcon,
    LockIcon, PlusIcon, RefreshIcon, SendIcon, SettingsIcon, ShieldIcon, SparklesIcon, WalletIcon,
};
use zeroize::Zeroize;
use crate::components::wallet_shared::{format_btc_fiat_reactive, is_balance_hidden};
use crate::components::{ConfirmModal, Terms, TermsAcceptanceModal, TokenList, TransactionHistory};
use crate::stores::{auth_store, cashu, cashu_cdk_bridge, nostr_client};

/// Cross-hub prefill intent routed into [`CashuWalletWorkspace`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CashuPrefillAction {
    ClaimToken(String),
    PayRequest(String),
    SendLightning(String),
    ReceiveLightning,
}

/// Active tab inside [`CashuWalletWorkspace`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CashuWalletTab {
    #[default]
    Home,
    Transfer,
    Activity,
    Settings,
}

impl CashuWalletTab {
    pub fn from_param(tab: Option<&str>) -> Self {
        match tab.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("transfer") | Some("send") | Some("receive") => Self::Transfer,
            Some("activity") | Some("history") => Self::Activity,
            Some("settings") | Some("mints") => Self::Settings,
            _ => Self::Home,
        }
    }

    pub fn as_param(self) -> Option<String> {
        match self {
            Self::Home => None,
            Self::Transfer => Some("transfer".to_string()),
            Self::Activity => Some("activity".to_string()),
            Self::Settings => Some("settings".to_string()),
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Home => "Home",
            Self::Transfer => "Send & Receive",
            Self::Activity => "Activity",
            Self::Settings => "Settings",
        }
    }
}

#[component]
pub fn CashuWalletWorkspace(
    #[props(default)]
    initial_tab: Option<String>,
    #[props(default)]
    external_prefill: Option<Signal<Option<CashuPrefillAction>>>,
    #[props(default)]
    on_tab_change: Option<EventHandler<Option<String>>>,
) -> Element {
    let mut active_tab = use_signal(|| CashuWalletTab::from_param(initial_tab.as_deref()));
    let mut last_tab_param = use_signal(|| initial_tab.clone());
    if *last_tab_param.peek() != initial_tab {
        last_tab_param.set(initial_tab.clone());
        active_tab.set(CashuWalletTab::from_param(initial_tab.as_deref()));
    }

    let mut show_setup_wizard = use_signal(|| false);
    let mut show_send_modal = use_signal(|| false);
    let mut show_receive_modal = use_signal(|| false);
    let mut show_onchain_modal = use_signal(|| false);
    let mut show_lightning_deposit_modal = use_signal(|| false);
    let mut show_lightning_withdraw_modal = use_signal(|| false);
    let mut lightning_prefill_invoice = use_signal(|| Option::<String>::None);
    let mut show_optimize_modal = use_signal(|| false);
    let mut show_add_mint_modal = use_signal(|| false);
    let mut show_discover_modal = use_signal(|| false);
    let mut show_transfer_modal = use_signal(|| false);
    let mut show_create_request_modal = use_signal(|| false);
    let mut show_pay_request_modal = use_signal(|| false);
    let mut pay_request_prefill = use_signal(|| Option::<String>::None);
    let mut show_nutzap_settings_modal = use_signal(|| false);
    let mut show_nutzap_inbox_modal = use_signal(|| false);
    let mut show_health_modal = use_signal(|| false);
    let mut show_reveal_backup_confirm = use_signal(|| false);
    let mut backup_phrase_info = use_signal(|| Option::<cashu::mint_backup::BackupPhraseInfo>::None);
    let mut backup_status = use_signal(|| Option::<String>::None);
    let mut refreshing = use_signal(|| false);
    let mut init_started = use_signal(|| false);
    let mut last_init_session = use_signal(|| Option::<u64>::None);
    let mut claim_banner_token = use_signal(|| Option::<String>::None);
    let mut claim_status = use_signal(|| Option::<String>::None);
    let mut claiming = use_signal(|| false);

    // Handle incoming prefill actions from `/wallet` Universal QR.
    use_effect(move || {
        let Some(mut ext) = external_prefill else {
            return;
        };
        if ext.read().is_none() {
            return;
        }
        if let Some(action) = ext.take() {
            match action {
                CashuPrefillAction::ClaimToken(tok) => {
                    claim_banner_token.set(Some(tok));
                    active_tab.set(CashuWalletTab::Transfer);
                }
                CashuPrefillAction::PayRequest(req) => {
                    pay_request_prefill.set(Some(req));
                    show_pay_request_modal.set(true);
                }
                CashuPrefillAction::SendLightning(inv) => {
                    lightning_prefill_invoice.set(Some(inv));
                    show_lightning_withdraw_modal.set(true);
                }
                CashuPrefillAction::ReceiveLightning => {
                    show_lightning_deposit_modal.set(true);
                }
            }
        }
    });

    // Auto-initialize once authenticated, signer ready, relays applied, and terms accepted.
    use_effect(move || {
        let auth_now = auth_store::AUTH_STATE.read().is_authenticated;
        let current_gen = auth_store::session_generation();
        if *last_init_session.peek() != Some(current_gen) {
            last_init_session.set(Some(current_gen));
            init_started.set(false);
        }
        if !auth_now {
            init_started.set(false);
            return;
        }
        if *init_started.peek() {
            return;
        }
        let client_ok = *nostr_client::CLIENT_INITIALIZED.read();
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let relays_ok = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        if !client_ok || !has_signer || !relays_ok {
            return;
        }
        let terms = *cashu::TERMS_ACCEPTED.read();
        if terms.is_none() {
            init_started.set(true);
            spawn(async move {
                match cashu::check_terms_accepted().await {
                    Ok(accepted) => {
                        if !auth_store::session_current(current_gen) {
                            return;
                        }
                        if accepted
                            && let Err(e) = cashu::init_wallet().await
                        {
                            log::error!("CashuWorkspace init failed: {e}");
                        }
                    }
                    Err(e) => {
                        log::error!("CashuWorkspace terms check failed: {e}");
                        if let Ok(mut w) = init_started.try_write() {
                            *w = false;
                        }
                    }
                }
            });
            return;
        }
        if terms == Some(true)
            && matches!(
                *cashu::WALLET_STATUS.read(),
                cashu::WalletStatus::Uninitialized
            )
        {
            init_started.set(true);
            spawn(async move {
                if let Err(e) = cashu::init_wallet().await {
                    log::error!("CashuWorkspace init failed: {e}");
                }
            });
        }
    });

    let is_authenticated = auth_store::AUTH_STATE.read().is_authenticated;
    let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
    let wallet_status = cashu::WALLET_STATUS.read().clone();
    let wallet_state_uninitialized = cashu::WALLET_STATE
        .read()
        .as_ref()
        .is_some_and(|w| !w.initialized);
    let terms_status = *cashu::TERMS_ACCEPTED.read();
    let should_show_wizard = wallet_state_uninitialized || *show_setup_wizard.read();
    let is_recovering = matches!(wallet_status, cashu::WalletStatus::Recovering);
    let is_ready = matches!(
        wallet_status,
        cashu::WalletStatus::Ready | cashu::WalletStatus::Recovering
    ) && !should_show_wizard;

    let balances = cashu_cdk_bridge::WALLET_BALANCES.read().clone();
    let non_sat_units: Vec<cashu_cdk_bridge::UnitBalance> =
        balances.non_sat_units().cloned().collect();
    let mints = cashu::get_mints();
    let proof_count = cashu::get_total_proof_count();
    let hide_balances = is_balance_hidden();
    let fiat_str = format_btc_fiat_reactive(balances.available);
    let current_tab = *active_tab.read();

    let mut switch_tab = move |next: CashuWalletTab| {
        active_tab.set(next);
        if let Some(cb) = on_tab_change {
            cb.call(next.as_param());
        }
    };

    rsx! {
        div { class: "space-y-5",
            if !is_authenticated {
                div { class: "flex flex-col items-center justify-center py-12 px-6 text-center rounded-2xl border border-border bg-card space-y-3",
                    div { class: "w-12 h-12 rounded-full bg-blue-500/12 text-blue-500 flex items-center justify-center",
                        LockIcon { class: "w-5 h-5".to_string() }
                    }
                    p { class: "text-sm font-semibold text-foreground", "Sign in to access Cashu eCash" }
                    p { class: "text-xs text-muted-foreground max-w-sm",
                        "Your NIP-60 proofs are encrypted with your Nostr signer and backed by your Funding Key."
                    }
                }
            } else if terms_status == Some(false) {
                div { class: "rounded-2xl border border-border bg-card p-6 space-y-3",
                    p { class: "text-sm font-semibold text-foreground", "Accept Cashu Terms to Continue" }
                    p { class: "text-xs text-muted-foreground",
                        "Cashu eCash is custodial at each mint you choose. Review and accept the terms before initializing."
                    }
                    TermsAcceptanceModal {
                        terms: Terms::Cashu,
                        on_accept: move |_| {
                            spawn(async move {
                                if let Err(e) = cashu::init_wallet().await {
                                    log::error!("Failed to initialize Cashu wallet: {e}");
                                }
                            });
                        },
                    }
                }
            } else if !client_initialized
                || !has_signer
                || !relays_applied
                || terms_status.is_none()
                || matches!(wallet_status, cashu::WalletStatus::Loading)
            {
                div { class: "space-y-4 animate-pulse",
                    div { class: "rounded-2xl bg-card border border-border/70 p-6 space-y-5",
                        div { class: "space-y-2",
                            div { class: "h-3.5 w-28 bg-muted rounded-full" }
                            div { class: "h-10 w-44 bg-muted rounded-xl" }
                            div { class: "h-3.5 w-24 bg-muted/70 rounded-full" }
                        }
                        div { class: "grid grid-cols-2 sm:grid-cols-4 gap-2",
                            for idx in 0..4 {
                                div { key: "w-act-sk-{idx}", class: "h-10 rounded-xl bg-muted/80" }
                            }
                        }
                    }
                    p { class: "text-center text-xs text-muted-foreground",
                        if !client_initialized {
                            "Connecting to Nostr relays…"
                        } else if terms_status.is_none() {
                            "Checking wallet access…"
                        } else {
                            "Syncing encrypted Cashu proofs…"
                        }
                    }
                }
            } else if let cashu::WalletStatus::Error(ref error_msg) = wallet_status {
                div { class: "rounded-2xl border border-border bg-card p-6 text-center space-y-4",
                    div { class: "w-12 h-12 rounded-full bg-destructive/12 text-destructive flex items-center justify-center mx-auto",
                        AlertTriangleIcon { class: "w-5 h-5".to_string() }
                    }
                    div { class: "space-y-1",
                        h3 { class: "text-base font-bold text-destructive", "Error loading Cashu wallet" }
                        p { class: "text-xs text-muted-foreground break-words", "{error_msg}" }
                    }
                    if error_msg.contains("FUNDS_KEY_REQUIRED") {
                        div { class: "max-w-md mx-auto bg-muted/40 border border-border/70 rounded-2xl p-4 text-left space-y-3",
                            p { class: "text-xs text-foreground leading-relaxed",
                                "Set up a 24-word BIP-39 Funds Recovery Phrase so your Cashu wallet works deterministically with your external signer."
                            }
                            button {
                                r#type: "button",
                                class: "px-4 py-2 text-xs font-semibold bg-blue-500 hover:bg-blue-600 text-white rounded-full transition cursor-pointer",
                                onclick: move |_| {
                                    *crate::stores::onboarding::FUNDS_KEY_MODAL_OPEN.write() = true;
                                },
                                "Set Up 24-Word Funds Phrase"
                            }
                        }
                    } else if error_msg.contains("private key login") {
                        div { class: "max-w-md mx-auto bg-muted/40 border border-border/70 rounded-2xl p-4 text-left space-y-1.5",
                            p { class: "text-xs font-medium text-foreground",
                                "NIP-60 Cashu wallets require encryption access from your signer."
                            }
                            p { class: "text-xs text-muted-foreground",
                                "Authorize NIP-44 decryption in your browser extension or remote signer, then retry."
                            }
                        }
                    }
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-full bg-blue-500 hover:bg-blue-600 text-white text-xs font-semibold transition cursor-pointer",
                        onclick: move |_| {
                            spawn(async move {
                                if let Err(e) = cashu::init_wallet().await {
                                    log::error!("Failed to retry Cashu wallet init: {e}");
                                }
                            });
                        },
                        RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                        "Retry"
                    }
                }
            } else if should_show_wizard {
                CashuSetupWizard {
                    on_complete: move |_| {
                        show_setup_wizard.set(false);
                        spawn(async move {
                            let _ = cashu::init_wallet().await;
                        });
                    },
                }
            } else if !is_ready {
                div { class: "rounded-2xl border border-border bg-card p-6 flex items-center justify-between gap-3",
                    div { class: "space-y-1",
                        p { class: "text-sm font-semibold text-foreground", "Initialize Cashu eCash Wallet" }
                        p { class: "text-xs text-muted-foreground",
                            "Load your NIP-60 mints and proofs from Nostr relays."
                        }
                    }
                    button {
                        r#type: "button",
                        class: "px-3.5 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 transition cursor-pointer",
                        onclick: move |_| {
                            spawn(async move {
                                let _ = cashu::init_wallet().await;
                            });
                        },
                        "Load Wallet"
                    }
                }
            } else {
                // ── Cashu Balance Hero ──
                section { class: "rounded-2xl border border-border bg-card p-5 sm:p-6 space-y-5 shadow-xs",
                    div { class: "flex flex-wrap items-start justify-between gap-3",
                        div { class: "space-y-1 min-w-0",
                            div { class: "flex items-center gap-2 text-xs font-medium text-muted-foreground",
                                WalletIcon { class: "w-3.5 h-3.5 text-blue-500".to_string() }
                                span { "Cashu eCash Balance" }
                                span { class: "text-[11px]", "· {mints.len()} mint(s)" }
                                if is_recovering {
                                    span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-blue-500/12 text-blue-600 dark:text-blue-400 text-[10px] font-semibold",
                                        "Syncing proofs…"
                                    }
                                }
                            }
                            div { class: "text-2xl sm:text-3xl font-bold tracking-tight text-foreground font-mono tabular-nums break-all",
                                if hide_balances { "••••" } else { "{format_sats_exact(balances.available)}" }
                            }
                            div { class: "flex flex-wrap items-center gap-2 text-xs text-muted-foreground",
                                if hide_balances {
                                    span { class: "font-mono", "Balance hidden" }
                                } else {
                                    if let Some(ref fiat) = fiat_str {
                                        span { class: "font-semibold text-blue-600 dark:text-blue-400 tabular-nums",
                                            "≈ {fiat}"
                                        }
                                    }
                                    if balances.pending > 0 {
                                        span { class: "text-amber-600 dark:text-amber-400 font-mono tabular-nums",
                                            "· {format_sats_exact(balances.pending)} pending"
                                        }
                                    }
                                }
                            }
                            if !non_sat_units.is_empty() {
                                div { class: "flex flex-wrap items-center gap-1.5 pt-1",
                                    for ub in non_sat_units.iter() {
                                        span {
                                            key: "cashu-unit-{ub.unit}",
                                            class: "inline-flex items-center gap-1 px-2.5 py-0.5 rounded-full border border-border bg-muted/60 text-xs font-semibold font-mono tabular-nums text-foreground",
                                            if hide_balances {
                                                "+ ••••"
                                            } else {
                                                "+ {format_cashu_amount(ub.available, &ub.unit)}"
                                            }
                                            if !hide_balances && ub.pending > 0 {
                                                span { class: "text-[11px] text-amber-600 dark:text-amber-400",
                                                    "({format_cashu_amount(ub.pending, &ub.unit)} pending)"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        div { class: "flex items-center gap-1.5 shrink-0",
                            button {
                                r#type: "button",
                                class: "cursor-pointer",
                                onclick: move |_| show_nutzap_inbox_modal.set(true),
                                NutzapBadge { count: None, value: None }
                            }
                            WalletHealthIndicator {
                                on_open_modal: move |_| show_health_modal.set(true),
                            }
                            button {
                                r#type: "button",
                                aria_label: "Refresh wallet",
                                title: "Refresh wallet",
                                disabled: *refreshing.read(),
                                class: "p-2 rounded-full border border-border bg-background hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer disabled:opacity-50",
                                onclick: move |_| {
                                    refreshing.set(true);
                                    spawn(async move {
                                        let _ = cashu::refresh_wallet().await;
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
                        }
                    }

                    // 4 Primary Quick Actions
                    div { class: "grid grid-cols-2 sm:grid-cols-4 gap-2",
                        button {
                            r#type: "button",
                            class: "flex items-center justify-center gap-1.5 py-2.5 px-3 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 transition cursor-pointer",
                            onclick: move |_| show_send_modal.set(true),
                            SendIcon { class: "w-3.5 h-3.5".to_string() }
                            "Send eCash"
                        }
                        button {
                            r#type: "button",
                            class: "flex items-center justify-center gap-1.5 py-2.5 px-3 rounded-xl border border-border bg-background hover:bg-accent text-foreground text-xs font-semibold transition cursor-pointer",
                            onclick: move |_| show_receive_modal.set(true),
                            DownloadIcon { class: "w-3.5 h-3.5".to_string() }
                            "Receive eCash"
                        }
                        button {
                            r#type: "button",
                            class: "flex items-center justify-center gap-1.5 py-2.5 px-3 rounded-xl border border-border bg-background hover:bg-accent text-foreground text-xs font-semibold transition cursor-pointer",
                            onclick: move |_| show_lightning_deposit_modal.set(true),
                            BoltIcon { class: "w-3.5 h-3.5 text-amber-500".to_string() }
                            "LN Deposit"
                        }
                        button {
                            r#type: "button",
                            class: "flex items-center justify-center gap-1.5 py-2.5 px-3 rounded-xl border border-border bg-background hover:bg-accent text-foreground text-xs font-semibold transition cursor-pointer",
                            onclick: move |_| {
                                lightning_prefill_invoice.set(None);
                                show_lightning_withdraw_modal.set(true);
                            },
                            BoltIcon { class: "w-3.5 h-3.5 text-orange-500".to_string() }
                            "Pay Lightning"
                        }
                    }

                    if proof_count > 8 {
                        div { class: "pt-3 border-t border-border/70",
                            button {
                                r#type: "button",
                                class: "w-full py-2 px-3 rounded-xl border border-border bg-muted/40 hover:bg-accent text-xs font-semibold text-foreground transition flex items-center justify-center gap-1.5 cursor-pointer",
                                onclick: move |_| show_optimize_modal.set(true),
                                SparklesIcon { class: "w-3.5 h-3.5 text-blue-500 shrink-0".to_string() }
                                span { "Optimize Wallet ({proof_count} proofs)" }
                            }
                        }
                    }
                }

                LegacyWalletUpgradeBanner {}

                // Pending QR-scanned token claim banner
                if let Some(ref tok) = *claim_banner_token.read() {
                    {
                        let tok_clone = tok.clone();
                        rsx! {
                            div { class: "rounded-xl border border-blue-500/35 bg-blue-500/10 p-3.5 flex flex-wrap items-center justify-between gap-3",
                                div { class: "min-w-0 space-y-0.5",
                                    p { class: "text-xs font-semibold text-foreground", "Cashu Token Ready to Claim" }
                                    p { class: "text-[11px] font-mono text-muted-foreground truncate",
                                        "{crate::components::wallet_shared::truncate_middle(&tok_clone, 18, 12)}"
                                    }
                                    if let Some(ref msg) = *claim_status.read() {
                                        p { class: "text-xs text-primary font-medium", "{msg}" }
                                    }
                                }
                                div { class: "flex items-center gap-2",
                                    button {
                                        r#type: "button",
                                        disabled: *claiming.read(),
                                        class: "px-3 py-1.5 rounded-lg bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 transition cursor-pointer disabled:opacity-50",
                                        onclick: move |_| {
                                            let t = tok_clone.clone();
                                            claiming.set(true);
                                            claim_status.set(None);
                                            spawn(async move {
                                                let opts = cashu::ReceiveTokensOptions {
                                                    preimages: vec![],
                                                    require_dleq: false,
                                                };
                                                match cashu::receive_tokens_with_details(t, opts).await {
                                                    Ok(summary) => {
                                                        claim_status.set(Some(format!(
                                                            "Claimed {}!",
                                                            format_cashu_amount(
                                                                summary.amount,
                                                                &summary.unit,
                                                            )
                                                        )));
                                                        claim_banner_token.set(None);
                                                    }
                                                    Err(e) => {
                                                        claim_status.set(Some(format!("Claim failed: {e}")));
                                                    }
                                                }
                                                claiming.set(false);
                                            });
                                        },
                                        if *claiming.read() { "Claiming…" } else { "Claim Now" }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "px-2.5 py-1.5 rounded-lg border border-border text-xs text-muted-foreground hover:text-foreground cursor-pointer",
                                        onclick: move |_| claim_banner_token.set(None),
                                        "Dismiss"
                                    }
                                }
                            }
                        }
                    }
                }

                // Clean 4-tab underline bar
                nav {
                    class: "flex items-center gap-1 overflow-x-auto border-b border-border/70",
                    role: "tablist",
                    aria_label: "Cashu wallet tabs",
                    for t in [
                        CashuWalletTab::Home,
                        CashuWalletTab::Transfer,
                        CashuWalletTab::Activity,
                        CashuWalletTab::Settings,
                    ] {
                        {
                            let selected = current_tab == t;
                            rsx! {
                                button {
                                    key: "{t.label()}",
                                    r#type: "button",
                                    role: "tab",
                                    "aria-selected": selected,
                                    class: if selected {
                                        "px-4 py-2.5 text-xs font-semibold text-foreground border-b-2 border-blue-500 -mb-px transition whitespace-nowrap cursor-pointer"
                                    } else {
                                        "px-4 py-2.5 text-xs font-medium text-muted-foreground hover:text-foreground border-b-2 border-transparent -mb-px transition whitespace-nowrap cursor-pointer"
                                    },
                                    onclick: move |_| switch_tab(t),
                                    "{t.label()}"
                                }
                            }
                        }
                    }
                }

                match current_tab {
                    CashuWalletTab::Home => rsx! {
                        div { class: "space-y-4",
                            div { class: "flex flex-wrap items-center justify-between gap-2",
                                h3 { class: "text-sm font-bold text-foreground", "Tokens by Mint" }
                                div { class: "flex flex-wrap items-center gap-1.5",
                                    button {
                                        r#type: "button",
                                        class: "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-full border border-border bg-card hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                                        onclick: move |_| show_add_mint_modal.set(true),
                                        PlusIcon { class: "w-3.5 h-3.5".to_string() }
                                        "Add Mint"
                                    }
                                    button {
                                        r#type: "button",
                                        class: "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-full border border-border bg-card hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                                        onclick: move |_| show_discover_modal.set(true),
                                        CompassIcon { class: "w-3.5 h-3.5".to_string() }
                                        "Discover"
                                    }
                                    if mints.len() >= 2 {
                                        button {
                                            r#type: "button",
                                            class: "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-full border border-border bg-card hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                                            onclick: move |_| show_transfer_modal.set(true),
                                            ArrowsExchangeIcon { class: "w-3.5 h-3.5".to_string() }
                                            "Mint Swap"
                                        }
                                    }
                                }
                            }
                            TokenList {}
                        }
                    },
                    CashuWalletTab::Transfer => rsx! {
                        div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                            button {
                                r#type: "button",
                                class: "rounded-2xl border border-border bg-card hover:bg-accent/50 p-4 text-start space-y-1 transition cursor-pointer",
                                onclick: move |_| show_send_modal.set(true),
                                div { class: "text-sm font-semibold text-foreground", "Send Cashu Token" }
                                p { class: "text-xs text-muted-foreground", "Create an offline cashuB token or P2PK-locked token." }
                            }
                            button {
                                r#type: "button",
                                class: "rounded-2xl border border-border bg-card hover:bg-accent/50 p-4 text-start space-y-1 transition cursor-pointer",
                                onclick: move |_| show_receive_modal.set(true),
                                div { class: "text-sm font-semibold text-foreground", "Receive Cashu Token" }
                                p { class: "text-xs text-muted-foreground", "Paste or scan cashuA / cashuB / animated UR tokens." }
                            }
                            button {
                                r#type: "button",
                                class: "rounded-2xl border border-border bg-card hover:bg-accent/50 p-4 text-start space-y-1 transition cursor-pointer",
                                onclick: move |_| show_lightning_deposit_modal.set(true),
                                div { class: "text-sm font-semibold text-foreground", "Mint via Lightning (Deposit)" }
                                p { class: "text-xs text-muted-foreground", "Generate a BOLT11 invoice to fund any Cashu mint." }
                            }
                            button {
                                r#type: "button",
                                class: "rounded-2xl border border-border bg-card hover:bg-accent/50 p-4 text-start space-y-1 transition cursor-pointer",
                                onclick: move |_| {
                                    lightning_prefill_invoice.set(None);
                                    show_lightning_withdraw_modal.set(true);
                                },
                                div { class: "text-sm font-semibold text-foreground", "Melt to Lightning (Pay Invoice)" }
                                p { class: "text-xs text-muted-foreground", "Pay any BOLT11 invoice or Lightning Address from Cashu." }
                            }
                            button {
                                r#type: "button",
                                class: "rounded-2xl border border-border bg-card hover:bg-accent/50 p-4 text-start space-y-1 transition cursor-pointer",
                                onclick: move |_| show_create_request_modal.set(true),
                                div { class: "text-sm font-semibold text-foreground", "Create Payment Request (NUT-18)" }
                                p { class: "text-xs text-muted-foreground", "Generate a creqA/creqb request over Nostr or HTTP." }
                            }
                            button {
                                r#type: "button",
                                class: "rounded-2xl border border-border bg-card hover:bg-accent/50 p-4 text-start space-y-1 transition cursor-pointer",
                                onclick: move |_| show_pay_request_modal.set(true),
                                div { class: "text-sm font-semibold text-foreground", "Pay Payment Request (NUT-18)" }
                                p { class: "text-xs text-muted-foreground", "Settle a creqA/creqb eCash request." }
                            }
                            button {
                                r#type: "button",
                                class: "rounded-2xl border border-border bg-card hover:bg-accent/50 p-4 text-start space-y-1 transition cursor-pointer",
                                onclick: move |_| show_onchain_modal.set(true),
                                div { class: "text-sm font-semibold text-foreground", "On-Chain Bitcoin (NUT-30)" }
                                p { class: "text-xs text-muted-foreground", "Deposit or withdraw on-chain on supporting mints." }
                            }
                        }
                    },
                    CashuWalletTab::Activity => rsx! {
                        TransactionHistory {}
                    },
                    CashuWalletTab::Settings => rsx! {
                        div { class: "space-y-4",
                            div { class: "rounded-2xl border border-border bg-card p-4 space-y-3",
                                div { class: "flex items-center justify-between gap-2",
                                    div {
                                        h4 { class: "text-sm font-semibold text-foreground", "Nutzaps (NIP-61) & Proof Maintenance" }
                                        p { class: "text-xs text-muted-foreground",
                                            "Configure trusted Nutzap mints, check incoming Nutzaps, or consolidate proofs."
                                        }
                                    }
                                    SettingsIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                                }
                                div { class: "flex flex-wrap gap-2",
                                    button {
                                        r#type: "button",
                                        class: "px-3 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                                        onclick: move |_| show_nutzap_settings_modal.set(true),
                                        "Nutzap Settings"
                                    }
                                    button {
                                        r#type: "button",
                                        class: "px-3 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                                        onclick: move |_| show_nutzap_inbox_modal.set(true),
                                        "Nutzap Inbox"
                                    }
                                    button {
                                        r#type: "button",
                                        class: "px-3 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                                        onclick: move |_| show_optimize_modal.set(true),
                                        "Optimize Proofs ({proof_count})"
                                    }
                                    button {
                                        r#type: "button",
                                        class: "px-3 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                                        onclick: move |_| show_health_modal.set(true),
                                        "Wallet Health"
                                    }
                                }
                            }

                            div { class: "rounded-2xl border border-border bg-card p-4 space-y-3",
                                div { class: "flex flex-wrap items-center justify-between gap-2",
                                    div { class: "flex items-center gap-2",
                                        ShieldIcon { class: "w-4 h-4 text-blue-500 shrink-0".to_string() }
                                        h4 { class: "text-sm font-semibold text-foreground", "NUT-27 Mint List Backup & Seed Recovery" }
                                    }
                                    div { class: "flex flex-wrap gap-1.5",
                                        button {
                                            r#type: "button",
                                            class: "px-2.5 py-1 rounded-full bg-muted hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                                            onclick: move |_| {
                                                spawn(async move {
                                                    match cashu::mint_backup::publish_mint_backup().await {
                                                        Ok(id) => {
                                                            log::info!("NUT-27 mint backup queued: {id}");
                                                            backup_status.set(Some("Backup published".to_string()));
                                                        }
                                                        Err(e) => {
                                                            log::warn!("NUT-27 backup failed: {e}");
                                                            backup_status.set(Some(format!("Backup failed: {e}")));
                                                        }
                                                    }
                                                });
                                            },
                                            "Back up mints"
                                        }
                                        button {
                                            r#type: "button",
                                            class: "px-2.5 py-1 rounded-full bg-muted hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                                            onclick: move |_| {
                                                spawn(async move {
                                                    match cashu::mint_backup::restore_mint_backup().await {
                                                        Ok(Some(restored_mints)) => {
                                                            log::info!("NUT-27 restore: {} mints", restored_mints.len());
                                                            backup_status.set(Some(format!(
                                                                "Restored {} mint(s) from backup",
                                                                restored_mints.len()
                                                            )));
                                                            for mint in restored_mints {
                                                                if !cashu::mint_mgmt::get_mints().contains(&mint)
                                                                    && let Err(e) = cashu::mint_mgmt::add_mint(&mint).await
                                                                {
                                                                    log::warn!("re-add {mint}: {e}");
                                                                }
                                                            }
                                                            if let Err(e) = cashu::refresh_wallet().await {
                                                                log::warn!("refresh after restore: {e}");
                                                            }
                                                        }
                                                        Ok(None) => backup_status.set(Some(
                                                            "No backup found for this seed".to_string(),
                                                        )),
                                                        Err(e) => backup_status.set(Some(e)),
                                                    }
                                                });
                                            },
                                            "Restore"
                                        }
                                        button {
                                            r#type: "button",
                                            class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-muted hover:bg-accent text-xs font-medium text-foreground transition disabled:opacity-50 cursor-pointer",
                                            disabled: *cashu::SEED_RECOVERY_IN_PROGRESS.read(),
                                            title: "Scan all configured mints for deterministic NUT-09 proofs tied to your seed",
                                            onclick: move |_| cashu::start_seed_recovery_background(),
                                            RefreshIcon {
                                                class: if *cashu::SEED_RECOVERY_IN_PROGRESS.read() {
                                                    "w-3 h-3 animate-spin".to_string()
                                                } else {
                                                    "w-3 h-3".to_string()
                                                },
                                            }
                                            if *cashu::SEED_RECOVERY_IN_PROGRESS.read() {
                                                "Recovering..."
                                            } else {
                                                "Recover proofs"
                                            }
                                        }
                                        button {
                                            r#type: "button",
                                            class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-muted hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                                            onclick: move |_| show_reveal_backup_confirm.set(true),
                                            KeyIcon { class: "w-3 h-3".to_string() }
                                            "Reveal phrase"
                                        }
                                    }
                                }
                                p { class: "text-xs text-muted-foreground leading-relaxed",
                                    "Backs up your mint list encrypted under keys derived from a BIP-39 seed tied to your wallet. Any NUT-27 client can restore it when given the revealed backup phrase."
                                }
                                if let Some(ref msg) = *backup_status.read() {
                                    p { class: "text-xs font-medium text-blue-600 dark:text-blue-400", "{msg}" }
                                }
                                if let Some(ref msg) = *cashu::SEED_RECOVERY_STATUS.read() {
                                    p { class: "text-xs font-medium text-emerald-700 dark:text-emerald-400", "{msg}" }
                                }
                                if let Some(ref info) = *backup_phrase_info.read() {
                                    {
                                        let word_count = info.words.len();
                                        let is_master = info.is_master_funding_key;
                                        let phrase = info.words.join(" ");
                                        let box_class = if is_master {
                                            "rounded-xl border border-destructive/40 bg-destructive/10 p-3.5 space-y-2.5"
                                        } else {
                                            "rounded-xl border border-amber-500/35 bg-amber-500/10 p-3.5 space-y-2.5"
                                        };
                                        let warn_class = if is_master {
                                            "text-xs font-semibold text-destructive"
                                        } else {
                                            "text-xs font-semibold text-amber-700 dark:text-amber-300"
                                        };
                                        rsx! {
                                            div { class: "{box_class}",
                                                p { class: "{warn_class}",
                                                    if is_master {
                                                        "Write these {word_count} words down safely and NEVER share them. This is your master BIP-39 Funding Key — anyone with these words controls ALL funds across your built-in wallets (Cashu, Spark, Bitcoin Cash, Scruple, and Mostro) as well as your NUT-27 mint list."
                                                    } else {
                                                        "Write these {word_count} words down. Anyone with them can read your NUT-27 mint list (not your funds). Losing your Nostr login loses this phrase unless written down."
                                                    }
                                                }
                                                p { class: "text-xs sm:text-sm font-mono break-words leading-relaxed text-foreground bg-background/80 rounded-lg p-3 border border-border/60",
                                                    "{phrase}"
                                                }
                                                div { class: "flex flex-wrap items-center gap-2",
                                                    button {
                                                        r#type: "button",
                                                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full border border-border bg-card hover:bg-accent text-xs font-semibold cursor-pointer",
                                                        onclick: move |_| {
                                                            let mut p = backup_phrase_info
                                                                .peek()
                                                                .as_ref()
                                                                .map(|i| i.words.join(" "))
                                                                .unwrap_or_default();
                                                            spawn(async move {
                                                                let res = crate::platform::clipboard::copy_to_clipboard(&p).await;
                                                                p.zeroize();
                                                                match res {
                                                                    Ok(()) => backup_status.set(Some("Recovery phrase copied".to_string())),
                                                                    Err(e) => backup_status.set(Some(format!("Copy failed: {e}"))),
                                                                }
                                                            });
                                                        },
                                                        CopyIcon { class: "w-3.5 h-3.5".to_string() }
                                                        "Copy phrase"
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        class: "inline-flex items-center px-3 py-1.5 rounded-full border border-border bg-background hover:bg-accent text-xs font-medium text-muted-foreground hover:text-foreground cursor-pointer",
                                                        onclick: move |_| backup_phrase_info.set(None),
                                                        "Hide"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    },
                }
            }

            if *show_send_modal.read() {
                CashuSendModal { on_close: move |_| show_send_modal.set(false) }
            }
            if *show_receive_modal.read() {
                CashuReceiveModal { on_close: move |_| show_receive_modal.set(false) }
            }
            if *show_lightning_deposit_modal.read() {
                CashuReceiveLightningModal { on_close: move |_| show_lightning_deposit_modal.set(false) }
            }
            if *show_lightning_withdraw_modal.read() {
                CashuSendLightningModal {
                    initial_invoice: lightning_prefill_invoice.read().clone(),
                    on_close: move |_| {
                        show_lightning_withdraw_modal.set(false);
                        lightning_prefill_invoice.set(None);
                    },
                }
            }
            if *show_onchain_modal.read() {
                CashuOnchainModal { on_close: move |_| show_onchain_modal.set(false) }
            }
            if *show_optimize_modal.read() {
                CashuOptimizeModal { on_close: move |_| show_optimize_modal.set(false) }
            }
            if *show_add_mint_modal.read() {
                CashuAddMintModal {
                    on_close: move |_| show_add_mint_modal.set(false),
                    on_mint_added: move |_| {
                        spawn(async move {
                            let _ = cashu::refresh_wallet().await;
                        });
                    },
                }
            }
            if *show_discover_modal.read() {
                CashuMintDiscoveryModal {
                    on_close: move |_| show_discover_modal.set(false),
                    on_mint_selected: move |_| {
                        spawn(async move {
                            let _ = cashu::refresh_wallet().await;
                        });
                    },
                }
            }
            if *show_transfer_modal.read() {
                CashuTransferModal { on_close: move |_| show_transfer_modal.set(false) }
            }
            if *show_create_request_modal.read() {
                CashuCreateRequestModal { on_close: move |_| show_create_request_modal.set(false) }
            }
            if *show_pay_request_modal.read() {
                CashuPayRequestModal {
                    initial_request: pay_request_prefill.read().clone(),
                    on_close: move |_| {
                        show_pay_request_modal.set(false);
                        pay_request_prefill.set(None);
                    },
                }
            }
            if *show_nutzap_settings_modal.read() {
                NutzapSettingsModal { on_close: move |_| show_nutzap_settings_modal.set(false) }
            }
            if *show_nutzap_inbox_modal.read() {
                NutzapInbox { on_close: move |_| show_nutzap_inbox_modal.set(false) }
            }
            if *show_health_modal.read() {
                WalletHealthModal {
                    open: show_health_modal,
                    on_close: move |_| show_health_modal.set(false),
                }
            }
            if *show_reveal_backup_confirm.read() {
                {
                    let is_master = cashu::mint_backup::cashu_uses_unified_funding_key();
                    let title = if is_master {
                        "Reveal master Funding Key phrase?".to_string()
                    } else {
                        "Reveal mint-list backup phrase?".to_string()
                    };
                    let message = if is_master {
                        "Your master BIP-39 Funding Key recovery phrase will be shown on screen. \
                         Anyone with these words controls ALL funds across your built-in wallets \
                         (Cashu, Spark, Bitcoin Cash, Scruple, and Mostro) and your NUT-27 mint list. \
                         Make sure nobody is looking at your screen."
                            .to_string()
                    } else {
                        "The 24-word phrase behind your legacy NUT-27 mint-list backup will be \
                         shown on screen. Anyone with these words can read your mint list."
                            .to_string()
                    };
                    rsx! {
                        ConfirmModal {
                            title,
                            message,
                            confirm_text: Some("Reveal".to_string()),
                            on_confirm: move |_| {
                                show_reveal_backup_confirm.set(false);
                                spawn(async move {
                                    match cashu::mint_backup::backup_mnemonic_info().await {
                                        Ok(info) => backup_phrase_info.set(Some(info)),
                                        Err(e) => {
                                            log::warn!("Failed to derive backup phrase: {e}");
                                            backup_status.set(Some(e));
                                        }
                                    }
                                });
                            },
                            on_cancel: move |_| show_reveal_backup_confirm.set(false),
                        }
                    }
                }
            }
        }
    }
}
