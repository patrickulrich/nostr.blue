//! Persistent high-contrast warning banner rendered above [`super::ScrupleBalanceHero`]
//! whenever a SIP-0003 sub-seed compartment (derived or imported) is active.

use dioxus::prelude::*;
use nostrblue_protocol::scruple_types::ScrupleCompartmentRef;

use crate::components::icons::{AlertTriangleIcon, KeyIcon, SettingsIcon};
use crate::stores::scruple::{self, ScrupleWalletStoreStoreExt, SCRUPLE_WALLET};

#[component]
pub fn SubSeedBanner(on_open_settings: EventHandler<()>) -> Element {
    let store = SCRUPLE_WALLET.resolve();
    let active = store.active_compartment().read().clone();
    let prefs = store.prefs().read().clone();
    let imported = store.imported_compartments().read().clone();
    let mut switching = use_signal(|| false);
    let mut switch_err = use_signal(|| Option::<String>::None);

    if active.is_root() {
        return rsx! {};
    }

    let meta = match &active {
        ScrupleCompartmentRef::Derived { .. } => prefs
            .derived_compartments
            .iter()
            .find(|m| m.target == active)
            .cloned(),
        ScrupleCompartmentRef::Imported { .. } => {
            imported.iter().find(|m| m.target == active).cloned()
        }
        ScrupleCompartmentRef::Root => None,
    };

    let display_label = meta
        .as_ref()
        .map(|m| m.label.clone())
        .unwrap_or_else(|| active.short_label());
    let fingerprint = meta
        .as_ref()
        .map(|m| m.fingerprint_hex.clone())
        .filter(|fp| !fp.is_empty());
    let kind_badge = if active.is_imported() {
        "Imported Sub-Seed"
    } else {
        "Derived Sub-Seed"
    };
    let slot_badge = active
        .subseed_index()
        .map(|idx| format!("Slot #{idx}"))
        .unwrap_or_else(|| "Sub-Seed".to_string());
    let can_switch_root = scruple::has_root_24word_key();

    rsx! {
        div {
            role: "status",
            class: "rounded-2xl border border-amber-500/45 bg-amber-500/12 px-4 py-3 space-y-2 text-xs text-amber-950 dark:text-amber-100",
            div { class: "flex flex-wrap items-center justify-between gap-2.5",
                div { class: "flex items-start gap-2.5 min-w-0",
                    AlertTriangleIcon { class: "w-4 h-4 text-amber-600 dark:text-amber-400 shrink-0 mt-0.5".to_string() }
                    div { class: "space-y-0.5 min-w-0",
                        div { class: "flex flex-wrap items-center gap-1.5",
                            span { class: "font-semibold truncate", "{display_label}" }
                            span { class: "px-2 py-0.5 rounded-full bg-amber-500/20 text-amber-900 dark:text-amber-200 text-[10px] font-semibold font-mono",
                                "{slot_badge}"
                            }
                            span { class: "px-2 py-0.5 rounded-full border border-amber-500/35 text-[10px] font-medium",
                                "{kind_badge}"
                            }
                            if let Some(ref fp) = fingerprint {
                                span { class: "text-[10px] font-mono opacity-80",
                                    "fp:{fp}"
                                }
                            }
                        }
                        p { class: "text-[11px] opacity-90 leading-relaxed",
                            "Isolated SIP-0003 compartment — balances, keys, and storage are separate from your Root Wallet. Nostr Tips and the unified Portfolio balance cache are paused while active."
                        }
                    }
                }
                div { class: "flex flex-wrap items-center gap-1.5 shrink-0",
                    if can_switch_root {
                        button {
                            r#type: "button",
                            disabled: *switching.read(),
                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl bg-amber-600 hover:bg-amber-700 text-white text-[11px] font-semibold disabled:opacity-50 transition cursor-pointer",
                            onclick: move |_| {
                                switching.set(true);
                                switch_err.set(None);
                                spawn(async move {
                                    if let Err(e) =
                                        scruple::switch_compartment(ScrupleCompartmentRef::Root)
                                            .await
                                    {
                                        switch_err.set(Some(e));
                                    }
                                    switching.set(false);
                                });
                            },
                            KeyIcon { class: "w-3.5 h-3.5".to_string() }
                            if *switching.read() { "Switching…" } else { "Switch to Root Wallet" }
                        }
                    }
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-xl border border-amber-500/40 bg-background/70 hover:bg-background text-foreground text-[11px] font-medium transition cursor-pointer",
                        onclick: move |_| on_open_settings.call(()),
                        SettingsIcon { class: "w-3.5 h-3.5".to_string() }
                        "Manage"
                    }
                }
            }
            if let Some(ref err) = *switch_err.read() {
                p { class: "text-[11px] text-destructive font-medium break-words", "{err}" }
            }
        }
    }
}
