#[cfg(feature = "cashu")]
use crate::components::icons::{
    AlertTriangleIcon, CompassIcon, CopyIcon, KeyIcon, LockIcon, PlusIcon, RefreshIcon,
    SettingsIcon, ShieldIcon, WalletIcon,
};
#[cfg(feature = "cashu")]
use crate::components::PublishQueueIndicator;
#[cfg(feature = "cashu")]
use crate::routes::sidebar::MobileMenuAvatarTrigger;
#[cfg(feature = "cashu")]
use crate::routes::Route;
#[cfg(feature = "cashu")]
use crate::services::payments::btc_price;
#[cfg(feature = "cashu")]
use crate::stores::{auth_store, cashu, nostr_client};
use dioxus::prelude::*;

#[cfg(feature = "cashu")]
#[component]
pub fn CashuWallet() -> Element {
    // Clone/copy global signal values upfront so no `ReadableRef` guard spans `rsx!`.
    let is_authenticated = auth_store::AUTH_STATE.read().is_authenticated;
    let wallet_status = cashu::WALLET_STATUS.read().clone();
    let wallet_state_uninitialized = cashu::WALLET_STATE
        .read()
        .as_ref()
        .map(|w| !w.initialized)
        .unwrap_or(false);
    let terms_status = *cashu::TERMS_ACCEPTED.read();
    let mut show_setup_wizard = use_signal(|| false);
    let mut show_send_modal = use_signal(|| false);
    let mut show_receive_modal = use_signal(|| false);
    let mut show_onchain_modal = use_signal(|| false);
    let mut show_lightning_deposit_modal = use_signal(|| false);
    let mut show_lightning_withdraw_modal = use_signal(|| false);
    let mut show_optimize_modal = use_signal(|| false);
    let mut show_add_mint_modal = use_signal(|| false);
    let mut show_discover_modal = use_signal(|| false);
    let mut show_transfer_modal = use_signal(|| false);
    let mut show_create_request_modal = use_signal(|| false);
    let mut show_pay_request_modal = use_signal(|| false);
    let mut show_nutzap_settings_modal = use_signal(|| false);
    let mut show_nutzap_inbox_modal = use_signal(|| false);
    let mut refreshing = use_signal(|| false);
    let mut backup_status = use_signal(|| None::<String>);
    // NUT-27 reveal-phrase flow: confirm → derive words + sensitivity → display.
    let mut show_reveal_backup_confirm = use_signal(|| false);
    let mut backup_phrase_info = use_signal(|| None::<cashu::mint_backup::BackupPhraseInfo>);
    let mut init_started = use_signal(|| false);
    let mut last_init_session = use_signal(|| None::<u64>);

    // Ensure secondary display-currency FX rates are fresh for the balance card.
    use_effect(move || {
        spawn(async move {
            btc_price::ensure_prices_fresh().await;
        });
    });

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
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        if !client_initialized || !has_signer || !relays_applied {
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
                            log::error!("Failed to initialize wallet: {}", e);
                        }
                    }
                    Err(e) => {
                        log::error!("Failed to check terms: {}", e);
                        // Allow retry after a transient relay/signer error.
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
                    log::error!("Failed to initialize wallet: {}", e);
                }
            });
        }
    });

    let should_show_wizard = wallet_state_uninitialized || *show_setup_wizard.read();
    let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
    let is_ready = matches!(wallet_status, cashu::WalletStatus::Ready) && !should_show_wizard;

    rsx! {
        div { class: "min-h-dynamic-screen bg-background pb-mobile-shell sm:pb-safe-player",
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
                div { class: "h-[52px] max-w-4xl mx-auto px-3 sm:px-4 flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2 min-w-0",
                        div { class: "lg:hidden shrink-0",
                            MobileMenuAvatarTrigger {}
                        }
                        div { class: "w-7 h-7 rounded-full bg-blue-500/12 text-blue-500 flex items-center justify-center shrink-0",
                            WalletIcon { class: "w-4 h-4".to_string() }
                        }
                        h1 { class: "text-base sm:text-lg font-bold tracking-tight text-foreground truncate",
                            "Cashu Wallet"
                        }
                    }
                    div { class: "flex items-center gap-1.5 shrink-0",
                        Link {
                            to: Route::SettingsPayments {},
                            class: "inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-full border border-border/80 bg-card hover:bg-accent text-xs font-medium text-muted-foreground hover:text-foreground transition",
                            title: "Payments & Wallets Settings",
                            SettingsIcon { class: "w-3.5 h-3.5".to_string() }
                            span { class: "hidden sm:inline", "Payments" }
                        }
                        if is_ready {
                            button {
                                r#type: "button",
                                aria_label: "Refresh wallet",
                                title: "Refresh wallet",
                                disabled: *refreshing.read(),
                                class: "p-2 rounded-full border border-border/80 bg-card hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer disabled:opacity-50",
                                onclick: move |_| {
                                    refreshing.set(true);
                                    spawn(async move {
                                        if let Err(e) = cashu::refresh_wallet().await {
                                            log::error!("Failed to refresh wallet: {}", e);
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
                        }
                        div { class: "lg:hidden shrink-0",
                            PublishQueueIndicator {}
                        }
                    }
                }
            }

            if !is_authenticated {
                div { class: "flex flex-col items-center justify-center py-20 px-6 text-center max-w-md mx-auto",
                    div { class: "w-14 h-14 rounded-full nb-orb-surface text-blue-500 flex items-center justify-center mb-4",
                        LockIcon { class: "w-6 h-6".to_string() }
                    }
                    h2 { class: "text-lg font-bold text-foreground mb-1",
                        "Sign in to access your wallet"
                    }
                    p { class: "text-sm text-muted-foreground",
                        "Connect your account to create or access your NIP-60 encrypted Cashu wallet."
                    }
                }
            } else if terms_status == Some(false) {
                crate::components::TermsAcceptanceModal {
                    terms: crate::components::Terms::CashuWallet,
                    on_accept: move |_| {
                        spawn(async move {
                            if let Err(e) = cashu::init_wallet().await {
                                log::error!("Failed to initialize wallet: {}", e);
                            }
                        });
                    },
                }
            } else if !client_initialized
                || !*nostr_client::HAS_SIGNER.read()
                || !*crate::stores::relay::USER_RELAYS_APPLIED.read()
                || terms_status.is_none()
                || matches!(wallet_status, cashu::WalletStatus::Loading)
            {
                div { class: "max-w-4xl mx-auto p-4 space-y-6 animate-pulse",
                    div { class: "rounded-2xl bg-card border border-border/70 p-6 space-y-5",
                        div { class: "space-y-2",
                            div { class: "h-3.5 w-28 bg-muted rounded-full" }
                            div { class: "h-12 w-48 bg-muted rounded-xl" }
                            div { class: "h-3.5 w-24 bg-muted/70 rounded-full" }
                        }
                        div { class: "grid grid-cols-3 gap-3",
                            for idx in 0..3 {
                                div { key: "w-act-sk-{idx}", class: "h-11 rounded-xl bg-muted/80" }
                            }
                        }
                        div { class: "grid grid-cols-2 gap-3",
                            div { class: "h-11 rounded-xl bg-muted/60" }
                            div { class: "h-11 rounded-xl bg-muted/60" }
                        }
                    }
                    div { class: "space-y-3",
                        div { class: "h-5 w-36 bg-muted rounded-full" }
                        for idx in 0..2 {
                            div { key: "w-mint-sk-{idx}", class: "h-16 rounded-2xl bg-card border border-border/70 p-4 flex items-center justify-between",
                                div { class: "space-y-2",
                                    div { class: "h-3.5 w-40 bg-muted rounded-full" }
                                    div { class: "h-3 w-20 bg-muted/70 rounded-full" }
                                }
                                div { class: "h-4 w-24 bg-muted rounded-full" }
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
                div { class: "flex flex-col items-center justify-center py-16 px-6 text-center max-w-lg mx-auto space-y-4",
                    div { class: "w-14 h-14 rounded-full nb-orb-surface text-destructive flex items-center justify-center",
                        AlertTriangleIcon { class: "w-6 h-6".to_string() }
                    }
                    div { class: "space-y-1",
                        h3 { class: "text-lg font-bold text-destructive", "Error loading wallet" }
                        p { class: "text-sm text-muted-foreground", "{error_msg}" }
                    }
                    if error_msg.contains("FUNDS_KEY_REQUIRED") {
                        div { class: "w-full bg-card border border-border/70 rounded-2xl p-4 text-left space-y-3 shadow-xs",
                            p { class: "text-sm text-foreground",
                                "Set up a 24-word BIP-39 Funds Recovery Phrase so your Cashu wallet works deterministically with your external signer."
                            }
                            button {
                                r#type: "button",
                                class: "px-4 py-2 text-sm font-semibold bg-blue-500 hover:bg-blue-600 text-white rounded-full transition cursor-pointer",
                                onclick: move |_| {
                                    *crate::stores::onboarding::FUNDS_KEY_MODAL_OPEN.write() = true;
                                },
                                "Set Up 24-Word Funds Phrase"
                            }
                        }
                    } else if error_msg.contains("private key login") {
                        div { class: "w-full bg-card border border-border/70 rounded-2xl p-4 text-left space-y-2 shadow-xs",
                            p { class: "text-sm text-foreground",
                                "NIP-60 Cashu wallets require encryption access from your signer."
                            }
                            p { class: "text-xs text-muted-foreground",
                                "Authorize NIP-44 decryption in your browser extension or remote signer, then retry."
                            }
                        }
                    }
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-5 py-2 rounded-full bg-blue-500 hover:bg-blue-600 text-white text-sm font-semibold shadow-sm shadow-blue-500/25 transition cursor-pointer",
                        onclick: move |_| {
                            spawn(async move {
                                if let Err(e) = cashu::init_wallet().await {
                                    log::error!("Failed to retry wallet init: {}", e);
                                }
                            });
                        },
                        RefreshIcon { class: "w-4 h-4".to_string() }
                        "Retry"
                    }
                }
            } else if should_show_wizard {
                crate::components::CashuSetupWizard {
                    on_complete: move |_| {
                        show_setup_wizard.set(false);
                        spawn(async move {
                            if let Err(e) = cashu::init_wallet().await {
                                log::error!("Failed to reload wallet after setup: {}", e);
                            }
                        });
                    },
                }
            } else {
                div { class: "max-w-4xl mx-auto p-4 space-y-6",
                    crate::components::cashu::LegacyWalletUpgradeBanner {}
                    crate::components::WalletBalanceCard {
                        on_send: move |_| show_send_modal.set(true),
                        on_receive: move |_| show_receive_modal.set(true),
                        on_lightning_deposit: move |_| show_lightning_deposit_modal.set(true),
                        on_lightning_withdraw: move |_| show_lightning_withdraw_modal.set(true),
                        on_onchain: move |_| show_onchain_modal.set(true),
                        on_optimize: move |_| show_optimize_modal.set(true),
                        on_transfer: move |_| show_transfer_modal.set(true),
                        on_create_request: move |_| show_create_request_modal.set(true),
                        on_pay_request: move |_| show_pay_request_modal.set(true),
                        on_nutzap_settings: move |_| show_nutzap_settings_modal.set(true),
                        on_nutzap_inbox: move |_| show_nutzap_inbox_modal.set(true),
                    }

                    section { class: "space-y-3",
                        div { class: "flex items-center justify-between gap-2",
                            h2 { class: "text-base font-bold tracking-tight text-foreground",
                                "Tokens by Mint"
                            }
                            div { class: "flex items-center gap-2",
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 text-xs font-semibold bg-violet-500/12 hover:bg-violet-500/20 text-violet-600 dark:text-violet-400 rounded-full transition cursor-pointer",
                                    onclick: move |_| show_discover_modal.set(true),
                                    CompassIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Discover"
                                }
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 text-xs font-semibold bg-blue-500/12 hover:bg-blue-500/20 text-blue-600 dark:text-blue-400 rounded-full transition cursor-pointer",
                                    onclick: move |_| show_add_mint_modal.set(true),
                                    PlusIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Add Mint"
                                }
                            }
                        }
                        crate::components::TokenList {}

                        // NUT-27 mint-list backup
                        div { class: "rounded-2xl border border-border/70 bg-card p-4 shadow-xs space-y-2.5",
                            div { class: "flex flex-wrap items-center justify-between gap-2",
                                div { class: "flex items-center gap-2",
                                    ShieldIcon { class: "w-4 h-4 text-blue-500 shrink-0".to_string() }
                                    span { class: "text-xs font-semibold text-foreground",
                                        "Mint List Backup (NUT-27)"
                                    }
                                }
                                div { class: "flex flex-wrap gap-1.5",
                                    button {
                                        r#type: "button",
                                        class: "px-2.5 py-1 text-xs font-medium bg-muted hover:bg-accent text-foreground rounded-full transition cursor-pointer",
                                        onclick: move |_| {
                                            spawn(async move {
                                                match cashu::mint_backup::publish_mint_backup().await {
                                                    Ok(id) => {
                                                        log::info!("NUT-27 mint backup queued: {id}");
                                                        backup_status.set(Some("Backup published".to_string()));
                                                    }
                                                    Err(e) => {
                                                        log::warn!("NUT-27 backup failed: {e}");
                                                        backup_status.set(Some(e));
                                                    }
                                                }
                                            });
                                        },
                                        "Back up mints"
                                    }
                                    button {
                                        r#type: "button",
                                        class: "px-2.5 py-1 text-xs font-medium bg-muted hover:bg-accent text-foreground rounded-full transition cursor-pointer",
                                        onclick: move |_| {
                                            spawn(async move {
                                                match cashu::mint_backup::restore_mint_backup().await {
                                                    Ok(Some(mints)) => {
                                                        log::info!("NUT-27 restore: {} mints", mints.len());
                                                        backup_status.set(Some(format!(
                                                            "Restored {} mint(s) from backup",
                                                            mints.len()
                                                        )));
                                                        for mint in mints {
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
                                        class: "inline-flex items-center gap-1 px-2.5 py-1 text-xs font-medium bg-muted hover:bg-accent text-foreground rounded-full transition disabled:opacity-50 cursor-pointer",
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
                                        class: "inline-flex items-center gap-1 px-2.5 py-1 text-xs font-medium bg-muted hover:bg-accent text-foreground rounded-full transition cursor-pointer",
                                        onclick: move |_| show_reveal_backup_confirm.set(true),
                                        KeyIcon { class: "w-3 h-3".to_string() }
                                        "Reveal phrase"
                                    }
                                }
                            }
                            p { class: "text-xs text-muted-foreground leading-relaxed",
                                "Backs up your mint list encrypted under keys derived from a BIP-39 seed tied to your wallet. Any NUT-27 client can restore it when given the revealed backup phrase."
                            }
                            if let Some(status) = backup_status.read().as_ref() {
                                p { class: "text-xs font-medium text-blue-600 dark:text-blue-400", "{status}" }
                            }
                            if let Some(status) = cashu::SEED_RECOVERY_STATUS.read().as_ref() {
                                p { class: "text-xs font-medium text-emerald-700 dark:text-emerald-400", "{status}" }
                            }
                            if let Some(info) = backup_phrase_info.read().as_ref() {
                                {
                                    let word_count = info.words.len();
                                    let is_master = info.is_master_funding_key;
                                    let phrase = info.words.join(" ");
                                    let box_class = if is_master {
                                        "rounded-xl border border-destructive/40 bg-destructive/10 p-3.5 space-y-2.5"
                                    } else {
                                        "rounded-xl border border-amber-500/30 bg-amber-500/10 p-3.5 space-y-2.5"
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
                                            button {
                                                r#type: "button",
                                                class: "inline-flex items-center gap-1.5 px-3 py-1.5 text-xs font-semibold bg-card border border-border hover:bg-accent rounded-full transition cursor-pointer",
                                                onclick: move |_| {
                                                    let phrase = backup_phrase_info
                                                        .read()
                                                        .as_ref()
                                                        .map(|i| i.words.join(" "))
                                                        .unwrap_or_default();
                                                    spawn(async move {
                                                        match crate::platform::clipboard::copy_to_clipboard(&phrase).await {
                                                            Ok(()) => backup_status.set(Some(
                                                                "Recovery phrase copied".to_string(),
                                                            )),
                                                            Err(e) => {
                                                                backup_status.set(Some(format!(
                                                                    "Copy failed: {e}"
                                                                )))
                                                            }
                                                        }
                                                    });
                                                },
                                                CopyIcon { class: "w-3.5 h-3.5".to_string() }
                                                "Copy phrase"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    section { class: "space-y-3",
                        h2 { class: "text-base font-bold tracking-tight text-foreground",
                            "Transaction History"
                        }
                        crate::components::TransactionHistory {}
                    }
                }
            }

            if *show_send_modal.read() {
                crate::components::CashuSendModal { on_close: move |_| show_send_modal.set(false) }
            }
            if *show_receive_modal.read() {
                crate::components::CashuReceiveModal { on_close: move |_| show_receive_modal.set(false) }
            }
            if *show_lightning_deposit_modal.read() {
                crate::components::CashuReceiveLightningModal { on_close: move |_| show_lightning_deposit_modal.set(false) }
            }
            if *show_lightning_withdraw_modal.read() {
                crate::components::CashuSendLightningModal { on_close: move |_| show_lightning_withdraw_modal.set(false) }
            }
            if *show_onchain_modal.read() {
                crate::components::cashu::CashuOnchainModal { on_close: move |_| show_onchain_modal.set(false) }
            }
            if *show_optimize_modal.read() {
                crate::components::CashuOptimizeModal { on_close: move |_| show_optimize_modal.set(false) }
            }
            if *show_add_mint_modal.read() {
                crate::components::CashuAddMintModal {
                    on_close: move |_| show_add_mint_modal.set(false),
                    on_mint_added: move |_| {
                        spawn(async move {
                            if let Err(e) = cashu::refresh_wallet().await {
                                log::error!("Failed to refresh after adding mint: {}", e);
                            }
                        });
                    },
                }
            }
            if *show_discover_modal.read() {
                crate::components::CashuMintDiscoveryModal {
                    on_close: move |_| show_discover_modal.set(false),
                    on_mint_selected: move |_| {
                        spawn(async move {
                            if let Err(e) = cashu::refresh_wallet().await {
                                log::error!("Failed to refresh after adding mint: {}", e);
                            }
                        });
                    },
                }
            }
            if *show_transfer_modal.read() {
                crate::components::CashuTransferModal { on_close: move |_| show_transfer_modal.set(false) }
            }
            if *show_create_request_modal.read() {
                crate::components::CashuCreateRequestModal { on_close: move |_| show_create_request_modal.set(false) }
            }
            if *show_pay_request_modal.read() {
                crate::components::CashuPayRequestModal { on_close: move |_| show_pay_request_modal.set(false) }
            }
            if *show_nutzap_settings_modal.read() {
                crate::components::cashu::NutzapSettingsModal { on_close: move |_| show_nutzap_settings_modal.set(false) }
            }
            if *show_nutzap_inbox_modal.read() {
                crate::components::cashu::NutzapInbox { on_close: move |_| show_nutzap_inbox_modal.set(false) }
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
                        crate::components::ConfirmModal {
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
