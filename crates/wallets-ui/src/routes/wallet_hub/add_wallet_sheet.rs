//! Slide-over drawer (`Sheet`) for enabling or connecting currencies and
//! Bitcoin transfer providers from `/wallet`.

use dioxus::prelude::*;

use crate::components::icons::{
    BchIcon, BitcoinIcon, BoltIcon, LinkIcon, ScrupleIcon, SettingsIcon, WalletIcon, XIcon,
};
use crate::components::{Sheet, SheetContent, SheetDescription, SheetHeader, SheetSide, SheetTitle};
use crate::stores::ui::i18n::tr;

/// Action emitted when the user selects a wallet/provider to open or set up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddWalletAction {
    #[cfg(feature = "btc")]
    OpenBtcOnChain,
    OpenSpark,
    OpenCashu,
    OpenNwc,
    ConnectClinkDebit,
    OpenBch,
    OpenScruple,
}

#[component]
pub fn AddWalletSheet(
    mut open: Signal<bool>,
    on_close: EventHandler<()>,
    on_select: EventHandler<AddWalletAction>,
) -> Element {
    let is_open = *open.read();

    let mut choose = move |action: AddWalletAction| {
        open.set(false);
        on_select.call(action);
    };

    rsx! {
        Sheet {
            open: Some(is_open),
            on_open_change: move |next: bool| {
                open.set(next);
                if !next {
                    on_close.call(());
                }
            },
            SheetContent {
                side: SheetSide::Right,
                class: Some("w-full sm:max-w-md bg-background border-s border-border flex flex-col max-h-screen overflow-y-auto scrollbar-styled".to_string()),
                SheetHeader {
                    div { class: "flex items-center justify-between gap-2 p-4 border-b border-border",
                        div {
                            SheetTitle { class: "text-base font-bold text-foreground", {tr("wallets.add_wallet")} }
                            SheetDescription { class: "text-xs text-muted-foreground",
                                "Enable built-in self-custodial wallets or connect external Lightning providers."
                            }
                        }
                        button {
                            r#type: "button",
                            aria_label: tr("common.close"),
                            class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground cursor-pointer",
                            onclick: move |_| {
                                open.set(false);
                                on_close.call(());
                            },
                            XIcon { class: "w-4 h-4".to_string() }
                        }
                    }
                }

                div { class: "p-4 space-y-3 flex-1",
                    h4 { class: "text-[11px] font-semibold uppercase tracking-wider text-muted-foreground",
                        {format!("{} (BTC)", tr("wallets.bitcoin"))}
                    }

                    {
                        #[cfg(feature = "btc")]
                        {
                            rsx! {
                                button {
                                    r#type: "button",
                                    class: "w-full rounded-xl border border-border bg-card hover:bg-accent/50 p-3.5 flex items-center gap-3 text-start transition cursor-pointer",
                                    onclick: move |_| choose(AddWalletAction::OpenBtcOnChain),
                                    div { class: "w-9 h-9 rounded-full bg-orange-500/12 text-orange-600 dark:text-orange-400 flex items-center justify-center shrink-0",
                                        BitcoinIcon { class: "w-4 h-4".to_string() }
                                    }
                                    div { class: "min-w-0",
                                        div { class: "text-sm font-semibold text-foreground", {format!("{} {} (BIP-84 / Taproot)", tr("wallets.bitcoin"), tr("wallets.onchain"))} }
                                        p { class: "text-xs text-muted-foreground", "Self-custodial L1 Native SegWit + NIP-BC Taproot with PSBTs and RBF." }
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
                                    class: "w-full rounded-xl border border-border bg-card hover:bg-accent/50 p-3.5 flex items-center gap-3 text-start transition cursor-pointer",
                                    onclick: move |_| choose(AddWalletAction::OpenSpark),
                                    div { class: "w-9 h-9 rounded-full bg-orange-500/12 text-orange-600 dark:text-orange-400 flex items-center justify-center shrink-0",
                                        BoltIcon { class: "w-4 h-4".to_string() }
                                    }
                                    div { class: "min-w-0",
                                        div { class: "text-sm font-semibold text-foreground", {format!("{} · {}", tr("nav.spark_wallet"), tr("wallets.lightning"))} }
                                        p { class: "text-xs text-muted-foreground", "Self-custodial L2 Lightning + hosted Lightning Address." }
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
                                    class: "w-full rounded-xl border border-border bg-card hover:bg-accent/50 p-3.5 flex items-center gap-3 text-start transition cursor-pointer",
                                    onclick: move |_| choose(AddWalletAction::OpenCashu),
                                    div { class: "w-9 h-9 rounded-full bg-blue-500/12 text-blue-600 dark:text-blue-400 flex items-center justify-center shrink-0",
                                        WalletIcon { class: "w-4 h-4".to_string() }
                                    }
                                    div { class: "min-w-0",
                                        div { class: "text-sm font-semibold text-foreground", {format!("{} eCash (NIP-60 / 61)", tr("nav.cashu"))} }
                                        p { class: "text-xs text-muted-foreground", "Private bearer tokens, multi-mint support, and Nutzaps." }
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
                        class: "w-full rounded-xl border border-border bg-card hover:bg-accent/50 p-3.5 flex items-center gap-3 text-start transition cursor-pointer",
                        onclick: move |_| choose(AddWalletAction::OpenNwc),
                        div { class: "w-9 h-9 rounded-full bg-purple-500/12 text-purple-600 dark:text-purple-400 flex items-center justify-center shrink-0",
                            LinkIcon { class: "w-4 h-4".to_string() }
                        }
                        div { class: "min-w-0",
                            div { class: "text-sm font-semibold text-foreground", "Nostr Wallet Connect (NWC)" }
                            p { class: "text-xs text-muted-foreground", "Connect any NIP-47 external Lightning wallet." }
                        }
                    }

                    button {
                        r#type: "button",
                        class: "w-full rounded-xl border border-border bg-card hover:bg-accent/50 p-3.5 flex items-center gap-3 text-start transition cursor-pointer",
                        onclick: move |_| choose(AddWalletAction::ConnectClinkDebit),
                        div { class: "w-9 h-9 rounded-full bg-amber-500/12 text-amber-600 dark:text-amber-400 flex items-center justify-center shrink-0",
                            BoltIcon { class: "w-4 h-4".to_string() }
                        }
                        div { class: "min-w-0",
                            div { class: "text-sm font-semibold text-foreground", "CLINK Debit (ndebit1…)" }
                            p { class: "text-xs text-muted-foreground", "Spend-only remote Lightning debit with budget requests." }
                        }
                    }

                    h4 { class: "text-[11px] font-semibold uppercase tracking-wider text-muted-foreground pt-2",
                        "Other Currencies"
                    }

                    {
                        #[cfg(feature = "bch")]
                        {
                            rsx! {
                                button {
                                    r#type: "button",
                                    class: "w-full rounded-xl border border-border bg-card hover:bg-accent/50 p-3.5 flex items-center gap-3 text-start transition cursor-pointer",
                                    onclick: move |_| choose(AddWalletAction::OpenBch),
                                    div { class: "w-9 h-9 rounded-full bg-emerald-500/12 text-emerald-600 dark:text-emerald-400 flex items-center justify-center shrink-0",
                                        BchIcon { class: "w-4 h-4".to_string() }
                                    }
                                    div { class: "min-w-0",
                                        div { class: "text-sm font-semibold text-foreground", {format!("{} (BCH)", tr("nav.bch_wallet"))} }
                                        p { class: "text-xs text-muted-foreground", "Self-custodial L1 HD wallet over Fulcrum WSS." }
                                    }
                                }
                            }
                        }
                        #[cfg(not(feature = "bch"))]
                        {
                            rsx! {}
                        }
                    }

                    {
                        #[cfg(feature = "scruple")]
                        {
                            rsx! {
                                button {
                                    r#type: "button",
                                    class: "w-full rounded-xl border border-border bg-card hover:bg-accent/50 p-3.5 flex items-center gap-3 text-start transition cursor-pointer",
                                    onclick: move |_| choose(AddWalletAction::OpenScruple),
                                    div { class: "w-9 h-9 rounded-full bg-teal-500/12 text-teal-600 dark:text-teal-400 flex items-center justify-center shrink-0",
                                        ScrupleIcon { class: "w-4 h-4".to_string() }
                                    }
                                    div { class: "min-w-0",
                                        div { class: "text-sm font-semibold text-foreground", {format!("{} (XSL)", tr("nav.scruple_wallet"))} }
                                        p { class: "text-xs text-muted-foreground", "Post-quantum SIP-0002 eCash & L1 HD wallet." }
                                    }
                                }
                            }
                        }
                        #[cfg(not(feature = "scruple"))]
                        {
                            rsx! {}
                        }
                    }

                    div { class: "pt-3 border-t border-border",
                        Link {
                            to: crate::route_paths::settings_payments(),
                            class: "w-full inline-flex items-center justify-center gap-2 px-4 py-2.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-semibold text-foreground transition",
                            SettingsIcon { class: "w-3.5 h-3.5".to_string() }
                            "Manage 24-Word Funding Key & Rail Priority"
                        }
                    }
                }
            }
        }
    }
}
