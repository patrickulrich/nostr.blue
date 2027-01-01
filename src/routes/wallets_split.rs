//! Self-custodial multi-asset wallet routes, `SettingsPayments`, `ZapModal`,
//! and shared wallet modals wrapped behind a single coarse `wasm-split` boundary
//! (`module = "wallets"`).
//!
//! Excluded 100% from Google Play (`playstore`) builds (gated on
//! `any(feature = "cashu", feature = "scruple", feature = "bch", feature = "spark")`).

use std::sync::Once;

use dioxus::prelude::*;

use crate::components::lazy_vertical::LazyVerticalBoundary;
use crate::components::zap_modal::ZapModalProps;

static WALLETS_CHUNK_INIT: Once = Once::new();

fn ensure_wallets_chunk_initialized() {
    WALLETS_CHUNK_INIT.call_once(|| {
        // Store resets, trim hooks, and runtime store ports are registered
        // unconditionally at boot (`account_reset.rs` / `lifecycle_wiring.rs`).
        // The lazy chunk only registers UI embed/modal renderers on mount.
        nostrblue_wallets_ui::init();
    });
}

#[derive(Clone, PartialEq)]
pub enum WalletsChunkArgs {
    WalletHub {
        asset: Option<String>,
        wallet: Option<String>,
        tab: Option<String>,
        uri: Option<String>,
    },
    ClinkOfferPaySheet {
        open: Signal<bool>,
        offer_bech32: String,
        recipient_pubkey: Option<String>,
        on_close: EventHandler<()>,
    },
    SettingsPayments,
    ZapModal(Box<ZapModalProps>),
    #[cfg(feature = "cashu")]
    CashuSendLightningModal {
        initial_invoice: String,
        on_close: EventHandler<()>,
    },
    #[cfg(feature = "cashu")]
    CashuTokenCard { token: String },
    #[cfg(feature = "cashu")]
    LegacyWalletUpgradeBanner,
    #[cfg(feature = "scruple")]
    ScruplePayCheckoutModal {
        open: Signal<bool>,
        origin: String,
        invoice_id: String,
        expected_grains: Option<u64>,
        on_close: EventHandler<()>,
        on_settled: Option<EventHandler<(String, String)>>,
    },
}

fn render_wallets_chunk(args: WalletsChunkArgs) -> Element {
    ensure_wallets_chunk_initialized();
    match args {
        WalletsChunkArgs::WalletHub {
            asset,
            wallet,
            tab,
            uri,
        } => {
            rsx! {
                nostrblue_wallets_ui::routes::wallet_hub::WalletHub {
                    asset,
                    wallet,
                    tab,
                    uri,
                }
            }
        }
        WalletsChunkArgs::ClinkOfferPaySheet {
            open,
            offer_bech32,
            recipient_pubkey,
            on_close,
        } => {
            rsx! {
                nostrblue_wallets_ui::components::clink::ClinkOfferPaySheet {
                    open,
                    offer_bech32,
                    recipient_pubkey,
                    on_close,
                }
            }
        }
        WalletsChunkArgs::SettingsPayments => {
            rsx! { crate::routes::settings::settings_payments::SettingsPayments {} }
        }
        WalletsChunkArgs::ZapModal(props) => {
            rsx! { crate::components::zap_modal::ZapModalInner { inner: *props } }
        }
        #[cfg(feature = "cashu")]
        WalletsChunkArgs::CashuSendLightningModal {
            initial_invoice,
            on_close,
        } => {
            rsx! {
                nostrblue_wallets_ui::components::cashu::CashuSendLightningModal {
                    initial_invoice: Some(initial_invoice),
                    on_close,
                }
            }
        }
        #[cfg(feature = "cashu")]
        WalletsChunkArgs::CashuTokenCard { token } => {
            rsx! { nostrblue_wallets_ui::components::cashu::CashuTokenCard { token } }
        }
        #[cfg(feature = "cashu")]
        WalletsChunkArgs::LegacyWalletUpgradeBanner => {
            rsx! { nostrblue_wallets_ui::components::cashu::LegacyWalletUpgradeBanner {} }
        }
        #[cfg(feature = "scruple")]
        WalletsChunkArgs::ScruplePayCheckoutModal {
            open,
            origin,
            invoice_id,
            expected_grains,
            on_close,
            on_settled,
        } => {
            rsx! {
                nostrblue_wallets_ui::components::scruple::ScruplePayCheckoutModal {
                    open,
                    origin,
                    invoice_id,
                    expected_grains,
                    on_close,
                    on_settled,
                }
            }
        }
    }
}

crate::define_vertical_loader!(
    pub static WALLETS_LOADER: WalletsChunkArgs,
    module = "wallets",
    entry = render_wallets_chunk
);

#[component]
pub fn WalletHub(
    asset: Option<String>,
    wallet: Option<String>,
    tab: Option<String>,
    uri: Option<String>,
) -> Element {
    rsx! {
        crate::components::PrivacyLockGate {
            scope: crate::stores::privacy_lock::LockScope::Wallet,
            label: Some("Wallet".to_string()),
            LazyVerticalBoundary {
                loader: WALLETS_LOADER,
                args: WalletsChunkArgs::WalletHub {
                    asset,
                    wallet,
                    tab,
                    uri,
                },
                label: "Wallet".to_string(),
            }
        }
    }
}

#[component]
pub fn ClinkOfferPaySheetLazy(
    mut open: Signal<bool>,
    offer_bech32: String,
    #[props(default)]
    recipient_pubkey: Option<String>,
    on_close: EventHandler<()>,
) -> Element {
    if !*open.read() {
        return rsx! {};
    }
    rsx! {
        crate::components::PrivacyLockGate {
            scope: crate::stores::privacy_lock::LockScope::Wallet,
            label: Some("CLINK Offer".to_string()),
            on_cancel: move |_| {
                open.set(false);
                on_close.call(());
            },
            LazyVerticalBoundary {
                loader: WALLETS_LOADER,
                args: WalletsChunkArgs::ClinkOfferPaySheet {
                    open,
                    offer_bech32,
                    recipient_pubkey,
                    on_close,
                },
                label: "CLINK Offer".to_string(),
                compact: true,
            }
        }
    }
}

#[component]
pub fn SettingsPaymentsLazy() -> Element {
    rsx! {
        crate::components::PrivacyLockGate {
            scope: crate::stores::privacy_lock::LockScope::Wallet,
            label: Some("Payment Settings".to_string()),
            LazyVerticalBoundary {
                loader: WALLETS_LOADER,
                args: WalletsChunkArgs::SettingsPayments,
                label: "Payment Settings".to_string(),
            }
        }
    }
}

#[component]
pub fn ZapModalLazy(inner: ZapModalProps) -> Element {
    let on_close = inner.on_close;
    rsx! {
        crate::components::PrivacyLockGate {
            scope: crate::stores::privacy_lock::LockScope::Wallet,
            label: Some("Zap".to_string()),
            on_cancel: Some(on_close),
            LazyVerticalBoundary {
                loader: WALLETS_LOADER,
                args: WalletsChunkArgs::ZapModal(Box::new(inner)),
                label: "Zap".to_string(),
                compact: true,
            }
        }
    }
}

#[cfg(feature = "cashu")]
#[component]
pub fn CashuSendLightningModalLazy(
    initial_invoice: String,
    on_close: EventHandler<()>,
) -> Element {
    rsx! {
        crate::components::PrivacyLockGate {
            scope: crate::stores::privacy_lock::LockScope::Wallet,
            label: Some("Cashu Payment".to_string()),
            on_cancel: Some(on_close),
            LazyVerticalBoundary {
                loader: WALLETS_LOADER,
                args: WalletsChunkArgs::CashuSendLightningModal {
                    initial_invoice,
                    on_close,
                },
                label: "Cashu Payment".to_string(),
                compact: true,
            }
        }
    }
}

#[cfg(feature = "cashu")]
#[component]
pub fn CashuTokenCardLazy(token: String) -> Element {
    let mut unlock_requested = use_signal(|| false);
    let wallet_locked = crate::stores::privacy_lock::is_scope_locked_tracked(
        crate::stores::privacy_lock::LockScope::Wallet,
    );
    use_effect(use_reactive(&wallet_locked, move |locked| {
        if !locked && *unlock_requested.peek() {
            unlock_requested.set(false);
        }
    }));

    if wallet_locked {
        let parsed_summary = nostrblue_protocol::cashu_types::decode_cashu_token_offline(&token)
            .ok()
            .map(|p| {
                nostrblue_protocol::cashu_types::format_cashu_amount(
                    p.total_amount,
                    p.unit.as_str(),
                )
            });
        return rsx! {
            div {
                class: "my-2 p-4 bg-amber-500/10 border border-amber-500/25 rounded-2xl flex items-center justify-between gap-3",
                onclick: move |e: MouseEvent| e.stop_propagation(),
                div { class: "flex items-center gap-2.5 min-w-0",
                    div { class: "w-7 h-7 rounded-full bg-amber-500/15 text-amber-600 dark:text-amber-400 flex items-center justify-center shrink-0",
                        crate::components::icons::LockIcon { class: "w-3.5 h-3.5".to_string() }
                    }
                    div { class: "min-w-0",
                        p { class: "text-sm font-semibold text-amber-700 dark:text-amber-300 truncate",
                            if let Some(ref amt) = parsed_summary {
                                "Cashu Token · {amt}"
                            } else {
                                "Cashu Token"
                            }
                        }
                        p { class: "text-xs text-muted-foreground",
                            "Wallet locked — authenticate to claim"
                        }
                    }
                }
                button {
                    r#type: "button",
                    class: "px-3.5 py-1.5 bg-amber-500 hover:bg-amber-600 text-white rounded-full text-xs font-semibold transition shrink-0 cursor-pointer",
                    onclick: move |e: MouseEvent| {
                        e.stop_propagation();
                        unlock_requested.set(true);
                    },
                    "Unlock & Claim"
                }
            }
            if *unlock_requested.read() {
                crate::components::PrivacyLockGate {
                    scope: crate::stores::privacy_lock::LockScope::Wallet,
                    label: Some("Cashu Token".to_string()),
                    on_cancel: move |_| {
                        unlock_requested.set(false);
                    },
                    {rsx! {}}
                }
            }
        };
    }

    rsx! {
        LazyVerticalBoundary {
            loader: WALLETS_LOADER,
            args: WalletsChunkArgs::CashuTokenCard { token },
            label: "Cashu Token".to_string(),
            compact: true,
        }
    }
}

#[cfg(feature = "cashu")]
#[component]
pub fn LegacyWalletUpgradeBannerLazy() -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: WALLETS_LOADER,
            args: WalletsChunkArgs::LegacyWalletUpgradeBanner,
            label: "Wallet Upgrade".to_string(),
            compact: true,
        }
    }
}

#[cfg(feature = "scruple")]
#[component]
pub fn ScruplePayCheckoutModalLazy(
    mut open: Signal<bool>,
    origin: String,
    invoice_id: String,
    #[props(default)]
    expected_grains: Option<u64>,
    on_close: EventHandler<()>,
    #[props(default)]
    on_settled: Option<EventHandler<(String, String)>>,
) -> Element {
    if !*open.read() {
        return rsx! {};
    }
    rsx! {
        crate::components::PrivacyLockGate {
            scope: crate::stores::privacy_lock::LockScope::Wallet,
            label: Some("Scruple Checkout".to_string()),
            on_cancel: move |_| {
                open.set(false);
                on_close.call(());
            },
            LazyVerticalBoundary {
                loader: WALLETS_LOADER,
                args: WalletsChunkArgs::ScruplePayCheckoutModal {
                    open,
                    origin,
                    invoice_id,
                    expected_grains,
                    on_close,
                    on_settled,
                },
                label: "Scruple Checkout".to_string(),
                compact: true,
            }
        }
    }
}
