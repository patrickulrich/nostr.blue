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
            crate::components::zap_modal::ZapModalInner(*props)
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
            on_close,
            on_settled,
        } => {
            rsx! {
                nostrblue_wallets_ui::components::scruple::ScruplePayCheckoutModal {
                    open,
                    origin,
                    invoice_id,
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
    open: Signal<bool>,
    offer_bech32: String,
    #[props(default)]
    recipient_pubkey: Option<String>,
    on_close: EventHandler<()>,
) -> Element {
    rsx! {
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

#[component]
pub fn SettingsPaymentsLazy() -> Element {
    rsx! { LazyVerticalBoundary { loader: WALLETS_LOADER, args: WalletsChunkArgs::SettingsPayments, label: "Payment Settings".to_string() } }
}

#[component]
pub fn ZapModalLazy(inner: ZapModalProps) -> Element {
    rsx! { LazyVerticalBoundary { loader: WALLETS_LOADER, args: WalletsChunkArgs::ZapModal(Box::new(inner)), label: "Zap".to_string(), compact: true } }
}

#[cfg(feature = "cashu")]
#[component]
pub fn CashuSendLightningModalLazy(
    initial_invoice: String,
    on_close: EventHandler<()>,
) -> Element {
    rsx! {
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

#[cfg(feature = "cashu")]
#[component]
pub fn CashuTokenCardLazy(token: String) -> Element {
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
    open: Signal<bool>,
    origin: String,
    invoice_id: String,
    on_close: EventHandler<()>,
    #[props(default)]
    on_settled: Option<EventHandler<(String, String)>>,
) -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: WALLETS_LOADER,
            args: WalletsChunkArgs::ScruplePayCheckoutModal {
                open,
                origin,
                invoice_id,
                on_close,
                on_settled,
            },
            label: "Scruple Checkout".to_string(),
            compact: true,
        }
    }
}
