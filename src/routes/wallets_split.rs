//! Self-custodial multi-asset wallet routes, `SettingsPayments`, `ZapModal`,
//! and shared wallet modals wrapped behind a single coarse `wasm-split` boundary
//! (`module = "wallets"`).
//!
//! Excluded 100% from Google Play (`playstore`) builds (gated on
//! `any(feature = "cashu", feature = "scruple", feature = "bch", feature = "spark")`).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Once;

use dioxus::prelude::*;
use nostrblue_core::lifecycle;
use nostrblue_core::stores::memory_trim::TrimLevel;

use crate::components::lazy_vertical::LazyVerticalBoundary;
use crate::components::zap_modal::ZapModalProps;

static WALLETS_CHUNK_INIT: Once = Once::new();
static WALLETS_CHUNK_INITIALIZED: AtomicBool = AtomicBool::new(false);

pub fn is_wallets_chunk_initialized() -> bool {
    WALLETS_CHUNK_INITIALIZED.load(Ordering::Acquire)
}

fn ensure_wallets_chunk_initialized() {
    WALLETS_CHUNK_INIT.call_once(|| {
        nostrblue_wallets_ui::init();
        WALLETS_CHUNK_INITIALIZED.store(true, Ordering::Release);
        lifecycle::register_vertical_signal_reset_hook(|| {
            #[cfg(feature = "cashu")]
            {
                nostrblue_wallets_ui::stores::cashu_cdk_bridge::clear_multi_wallet();
                nostrblue_wallets_ui::stores::cashu::internal::clear_seed_cache();
                nostrblue_wallets_ui::stores::cashu::internal::clear_nip44_decrypt_cache();
                nostrblue_wallets_ui::stores::cashu::offline_receive::clear_pending_offline_tokens();
                nostrblue_wallets_ui::stores::cashu::signals::reset_wallet_state();
            }
            #[cfg(feature = "scruple")]
            nostrblue_wallets_ui::stores::scruple::reset_scruple_state();
            #[cfg(feature = "bch")]
            nostrblue_wallets_ui::stores::bch::reset_bch_state();
            #[cfg(feature = "spark")]
            nostrblue_wallets_ui::stores::spark::reset_spark_state();
        });
        lifecycle::register_vertical_trim_hook(|level| match level {
            TrimLevel::Moderate => {
                #[cfg(feature = "cashu")]
                nostrblue_wallets_ui::stores::cashu::nutzap_signals::trim_nutzap_info_cache(500);
                #[cfg(feature = "scruple")]
                nostrblue_wallets_ui::stores::scruple::trim_tip_config_cache(500);
                #[cfg(feature = "bch")]
                nostrblue_wallets_ui::stores::bch::trim_address_cache(500);
                nostrblue_core::stores::clink_store::trim_nip05_offer_cache(128);
            }
            TrimLevel::Critical => {
                #[cfg(feature = "cashu")]
                nostrblue_wallets_ui::stores::cashu::nutzap_signals::trim_nutzap_info_cache(0);
                #[cfg(feature = "scruple")]
                nostrblue_wallets_ui::stores::scruple::trim_tip_config_cache(0);
                #[cfg(feature = "bch")]
                nostrblue_wallets_ui::stores::bch::trim_address_cache(0);
                nostrblue_core::stores::clink_store::trim_nip05_offer_cache(0);
            }
        });
    });
}

#[cfg(test)]
pub fn ensure_wallets_chunk_initialized_for_test() {
    ensure_wallets_chunk_initialized();
}

#[derive(Clone, PartialEq)]
pub enum WalletsChunkArgs {
    EnsureInit,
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
        WalletsChunkArgs::EnsureInit => rsx! {},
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

/// Ensure the `wallets` split chunk is loaded and has registered wallet ports/hooks.
pub async fn ensure_wallets_loaded() -> bool {
    if !WALLETS_LOADER.load().await {
        return false;
    }
    let _ = WALLETS_LOADER.try_call(WalletsChunkArgs::EnsureInit);
    true
}

#[component]
pub fn WalletHub(
    asset: Option<String>,
    wallet: Option<String>,
    tab: Option<String>,
    uri: Option<String>,
) -> Element {
    rsx! {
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
