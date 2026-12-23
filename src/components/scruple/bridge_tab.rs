//! 1-Click Scruple L1 On-Chain ↔ SIP-0002 eCash Bridge Tab for `/scruplewallet`.

use dioxus::prelude::*;
use nostrblue_protocol::scruple_tips::format_scruple_auto;
use nostrblue_scruple::MeltSpeed;

use super::{parse_scruple_input_to_grains, truncate_mid};
use crate::components::icons::ArrowsExchangeIcon;
use crate::stores::scruple::{self, ScrupleWalletStoreStoreExt, SCRUPLE_WALLET};

#[component]
pub fn ScrupleBridgeTab() -> Element {
    let store = SCRUPLE_WALLET.resolve();
    let federations = store.federations().read().clone();
    let l1_spendable = *store.onchain_spendable_grains().read();
    let ecash_balance = *store.ecash_balance_grains().read();

    // Deposit (L1 -> eCash)
    let mut dep_fed = use_signal(String::new);
    let mut dep_amount = use_signal(String::new);
    let mut dep_in_xsl = use_signal(|| true);
    let mut dep_busy = use_signal(|| false);
    let mut dep_msg = use_signal(|| None::<Result<String, String>>);

    // Withdraw (eCash -> L1)
    let mut wd_fed = use_signal(String::new);
    let mut wd_amount = use_signal(String::new);
    let mut wd_in_xsl = use_signal(|| true);
    let mut wd_speed = use_signal(|| MeltSpeed::Batched);
    let mut wd_busy = use_signal(|| false);
    let mut wd_msg = use_signal(|| None::<Result<String, String>>);

    rsx! {
        div { class: "grid grid-cols-1 md:grid-cols-2 gap-4",
            // ── L1 On-Chain -> SIP-0002 eCash ──
            section { class: "rounded-2xl border border-border bg-card p-5 space-y-4",
                div { class: "space-y-1",
                    div { class: "flex items-center gap-2 text-sm font-semibold text-foreground",
                        ArrowsExchangeIcon { class: "w-4 h-4 text-teal-500".to_string() }
                        span { "Deposit: On-Chain L1 → eCash" }
                    }
                    p { class: "text-xs text-muted-foreground",
                        "Spends from your L1 balance ({format_scruple_auto(l1_spendable)}) to a verified federation vault quote. eCash notes claim automatically after confirmation."
                    }
                }

                if federations.len() > 1 {
                    select {
                        class: "w-full px-3 py-2 rounded-lg border border-border bg-background text-xs text-foreground",
                        value: "{dep_fed.read()}",
                        onchange: move |evt| dep_fed.set(evt.value()),
                        option { value: "", "Default Federation" }
                        for f in federations.iter() {
                            option {
                                key: "{f.federation_id}",
                                value: "{f.federation_id}",
                                "{truncate_mid(&f.federation_id, 10, 8)}"
                            }
                        }
                    }
                }

                div { class: "space-y-1",
                    div { class: "flex items-center justify-between",
                        label { class: "text-xs font-medium text-foreground", "Amount" }
                        button {
                            r#type: "button",
                            class: "text-[11px] font-medium text-primary hover:underline cursor-pointer",
                            onclick: move |_| {
                                let next = !*dep_in_xsl.peek();
                                dep_in_xsl.set(next);
                            },
                            if *dep_in_xsl.read() { "Unit: XSL" } else { "Unit: grains" }
                        }
                    }
                    input {
                        r#type: "text",
                        class: "w-full px-3 py-2 rounded-lg border border-border bg-background text-sm font-mono text-foreground",
                        placeholder: if *dep_in_xsl.read() { "e.g. 1.0" } else { "e.g. 100000000" },
                        value: "{dep_amount.read()}",
                        oninput: move |evt| dep_amount.set(evt.value()),
                    }
                }

                if let Some(ref res) = *dep_msg.read() {
                    match res {
                        Ok(msg) => rsx! {
                            p { class: "text-xs text-emerald-600 dark:text-emerald-400 break-words", "{msg}" }
                        },
                        Err(err) => rsx! {
                            p { class: "text-xs text-destructive break-words", "{err}" }
                        },
                    }
                }

                button {
                    r#type: "button",
                    disabled: *dep_busy.read() || federations.is_empty(),
                    class: "w-full py-2.5 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 disabled:opacity-50 transition cursor-pointer",
                    onclick: move |_| {
                        let raw = dep_amount.peek().clone();
                        let xsl = *dep_in_xsl.peek();
                        let fed = dep_fed.peek().clone();
                        let grains = match parse_scruple_input_to_grains(&raw, xsl) {
                            Ok(g) => g,
                            Err(e) => {
                                dep_msg.set(Some(Err(e)));
                                return;
                            }
                        };
                        dep_busy.set(true);
                        dep_msg.set(None);
                        spawn(async move {
                            let fed_opt = if fed.is_empty() { None } else { Some(fed.as_str()) };
                            match scruple::bridge_deposit_l1_to_ecash(fed_opt, grains, None).await {
                                Ok(r) => {
                                    dep_msg.set(Some(Ok(format!(
                                        "Broadcast L1 tx {} for quote {}. Notes will claim automatically on confirmation.",
                                        truncate_mid(&r.l1_send.txid, 10, 8),
                                        truncate_mid(&r.quote_id, 8, 6)
                                    ))));
                                    dep_amount.set(String::new());
                                }
                                Err(e) => dep_msg.set(Some(Err(e))),
                            }
                            dep_busy.set(false);
                        });
                    },
                    if *dep_busy.read() { "Signing L1 Deposit…" } else { "Deposit to eCash" }
                }
            }

            // ── SIP-0002 eCash -> L1 On-Chain ──
            section { class: "rounded-2xl border border-border bg-card p-5 space-y-4",
                div { class: "space-y-1",
                    div { class: "flex items-center gap-2 text-sm font-semibold text-foreground",
                        ArrowsExchangeIcon { class: "w-4 h-4 text-teal-500".to_string() }
                        span { "Withdraw: eCash → On-Chain L1" }
                    }
                    p { class: "text-xs text-muted-foreground",
                        "Melts from your eCash balance ({format_scruple_auto(ecash_balance)}) straight to a fresh HD receive address in your L1 wallet."
                    }
                }

                if federations.len() > 1 {
                    select {
                        class: "w-full px-3 py-2 rounded-lg border border-border bg-background text-xs text-foreground",
                        value: "{wd_fed.read()}",
                        onchange: move |evt| wd_fed.set(evt.value()),
                        option { value: "", "Automatic (highest balance)" }
                        for f in federations.iter() {
                            option {
                                key: "{f.federation_id}",
                                value: "{f.federation_id}",
                                "{truncate_mid(&f.federation_id, 10, 8)} — {format_scruple_auto(f.unspent_grains)}"
                            }
                        }
                    }
                }

                div { class: "space-y-1",
                    div { class: "flex items-center justify-between",
                        label { class: "text-xs font-medium text-foreground", "Amount" }
                        button {
                            r#type: "button",
                            class: "text-[11px] font-medium text-primary hover:underline cursor-pointer",
                            onclick: move |_| {
                                let next = !*wd_in_xsl.peek();
                                wd_in_xsl.set(next);
                            },
                            if *wd_in_xsl.read() { "Unit: XSL" } else { "Unit: grains" }
                        }
                    }
                    input {
                        r#type: "text",
                        class: "w-full px-3 py-2 rounded-lg border border-border bg-background text-sm font-mono text-foreground",
                        placeholder: if *wd_in_xsl.read() { "e.g. 0.5" } else { "e.g. 50000" },
                        value: "{wd_amount.read()}",
                        oninput: move |evt| wd_amount.set(evt.value()),
                    }
                }

                div { class: "space-y-1",
                    label { class: "text-xs font-medium text-foreground", "Settlement Speed" }
                    div { class: "grid grid-cols-2 gap-2",
                        button {
                            r#type: "button",
                            class: if *wd_speed.read() == MeltSpeed::Batched {
                                "py-2 rounded-lg border-2 border-primary bg-primary/10 text-xs font-semibold text-foreground cursor-pointer"
                            } else {
                                "py-2 rounded-lg border border-border bg-background text-xs font-medium text-muted-foreground hover:text-foreground cursor-pointer"
                            },
                            onclick: move |_| wd_speed.set(MeltSpeed::Batched),
                            "Batched (Lower Fee)"
                        }
                        button {
                            r#type: "button",
                            class: if *wd_speed.read() == MeltSpeed::Immediate {
                                "py-2 rounded-lg border-2 border-primary bg-primary/10 text-xs font-semibold text-foreground cursor-pointer"
                            } else {
                                "py-2 rounded-lg border border-border bg-background text-xs font-medium text-muted-foreground hover:text-foreground cursor-pointer"
                            },
                            onclick: move |_| wd_speed.set(MeltSpeed::Immediate),
                            "Immediate"
                        }
                    }
                }

                if let Some(ref res) = *wd_msg.read() {
                    match res {
                        Ok(msg) => rsx! {
                            p { class: "text-xs text-emerald-600 dark:text-emerald-400 break-words", "{msg}" }
                        },
                        Err(err) => rsx! {
                            p { class: "text-xs text-destructive break-words", "{err}" }
                        },
                    }
                }

                button {
                    r#type: "button",
                    disabled: *wd_busy.read() || federations.is_empty(),
                    class: "w-full py-2.5 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 disabled:opacity-50 transition cursor-pointer",
                    onclick: move |_| {
                        let raw = wd_amount.peek().clone();
                        let xsl = *wd_in_xsl.peek();
                        let fed = wd_fed.peek().clone();
                        let speed = *wd_speed.peek();
                        let grains = match parse_scruple_input_to_grains(&raw, xsl) {
                            Ok(g) => g,
                            Err(e) => {
                                wd_msg.set(Some(Err(e)));
                                return;
                            }
                        };
                        wd_busy.set(true);
                        wd_msg.set(None);
                        spawn(async move {
                            let fed_opt = if fed.is_empty() { None } else { Some(fed.as_str()) };
                            match scruple::bridge_withdraw_ecash_to_l1(fed_opt, grains, speed).await {
                                Ok(r) => {
                                    wd_msg.set(Some(Ok(format!(
                                        "Melt submitted to fresh L1 address {} (HD #{}).",
                                        truncate_mid(&r.receive_address, 12, 8),
                                        r.receive_hd_index
                                    ))));
                                    wd_amount.set(String::new());
                                }
                                Err(e) => wd_msg.set(Some(Err(e))),
                            }
                            wd_busy.set(false);
                        });
                    },
                    if *wd_busy.read() { "Proving STARK & Melting…" } else { "Withdraw to L1 Wallet" }
                }
            }
        }
    }
}
