//! Modal to connect a CLINK Debit (`ndebit1…`) spend-only Lightning wallet.

use dioxus::prelude::*;
use nostrblue_protocol::clink::ClinkPointerParser;
use nostrblue_protocol::wallet_keys::rail_ids;

use crate::components::icons::{AlertTriangleIcon, ShieldIcon};
use crate::components::modal::ModalSize;
use crate::components::wallet_shared::truncate_middle;
use crate::components::Modal;
use crate::stores::{clink_store, settings_store};

#[component]
pub fn AddClinkDebitModal(
    mut open: Signal<bool>,
    #[props(default)]
    initial_pointer: Option<String>,
    on_close: EventHandler<()>,
    #[props(default)]
    on_added: Option<EventHandler<clink_store::ClinkDebitEntry>>,
) -> Element {
    let mut pointer_input = use_signal(|| initial_pointer.clone().unwrap_or_default());
    let mut alias_input = use_signal(String::new);
    let mut enable_rail = use_signal(|| true);
    let mut error_msg = use_signal(|| Option::<String>::None);

    let mut last_initial = use_signal(|| initial_pointer.clone());
    if *last_initial.peek() != initial_pointer {
        last_initial.set(initial_pointer.clone());
        if let Some(ref p) = initial_pointer {
            pointer_input.set(p.clone());
        }
    }

    let parsed_preview = ClinkPointerParser::parse_debit(pointer_input.read().trim());

    rsx! {
        Modal {
            open,
            title: Some("Connect CLINK Debit Wallet".to_string()),
            size: Some(ModalSize::Md),
            on_close: Some(on_close),
            div { class: "p-4 sm:p-5 space-y-4",
                p { class: "text-xs text-muted-foreground leading-relaxed",
                    "Paste an ndebit1… pointer from any CLINK-compatible Lightning wallet. CLINK Debits are spend-only — balances remain remote on your wallet."
                }

                div { class: "space-y-1.5",
                    label { class: "text-xs font-medium text-muted-foreground", "CLINK Debit Pointer (ndebit1…)" }
                    div { class: "flex gap-2",
                        input {
                            r#type: "text",
                            aria_label: "CLINK debit pointer",
                            placeholder: "ndebit1…",
                            value: "{pointer_input}",
                            class: "flex-1 rounded-xl border border-border bg-background px-3 py-2 text-xs font-mono text-foreground placeholder:text-muted-foreground/60 focus:outline-none focus:ring-2 focus:ring-primary/40",
                            oninput: move |evt| {
                                pointer_input.set(evt.value());
                                error_msg.set(None);
                            },
                        }
                        button {
                            r#type: "button",
                            class: "px-3 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground cursor-pointer",
                            onclick: move |_| {
                                spawn(async move {
                                    if let Ok(text) = crate::platform::clipboard::read_text_from_clipboard().await {
                                        pointer_input.set(text.trim().to_string());
                                        error_msg.set(None);
                                    }
                                });
                            },
                            "Paste"
                        }
                    }
                }

                if let Some(ref debit) = parsed_preview {
                    div { class: "rounded-xl border border-border bg-muted/40 p-3 space-y-1.5 text-xs",
                        div { class: "flex items-center gap-1.5 font-semibold text-emerald-600 dark:text-emerald-400",
                            ShieldIcon { class: "w-3.5 h-3.5".to_string() }
                            "Valid CLINK Debit Pointer"
                        }
                        div { class: "text-muted-foreground",
                            "Service pubkey: "
                            span { class: "font-mono text-foreground", "{truncate_middle(&debit.pubkey, 10, 8)}" }
                        }
                        div { class: "text-muted-foreground",
                            "Relays: {debit.relays.len()}"
                        }
                        if debit.is_session() {
                            div { class: "flex items-start gap-1.5 rounded-lg border border-amber-500/35 bg-amber-500/10 p-2 text-amber-700 dark:text-amber-300",
                                AlertTriangleIcon { class: "w-3.5 h-3.5 shrink-0 mt-0.5".to_string() }
                                span { "Single-use session pointer (k1) — valid for one payment only." }
                            }
                        }
                    }
                }

                div { class: "space-y-1.5",
                    label { class: "text-xs font-medium text-muted-foreground", "Display Label (optional)" }
                    input {
                        r#type: "text",
                        aria_label: "CLINK wallet label",
                        placeholder: "e.g., Daily Spending Debit",
                        value: "{alias_input}",
                        class: "w-full rounded-xl border border-border bg-background px-3 py-2 text-sm text-foreground focus:outline-none focus:ring-2 focus:ring-primary/40",
                        oninput: move |evt| alias_input.set(evt.value()),
                    }
                }

                label { class: "flex items-center gap-2 text-xs text-muted-foreground cursor-pointer select-none",
                    input {
                        r#type: "checkbox",
                        checked: *enable_rail.read(),
                        onchange: move |evt| enable_rail.set(evt.checked()),
                    }
                    "Enable CLINK Debit as a Bitcoin payment rail for zaps & checkouts"
                }

                if let Some(ref err) = *error_msg.read() {
                    div { class: "rounded-xl border border-destructive/35 bg-destructive/10 p-3 text-xs text-destructive",
                        "{err}"
                    }
                }

                div { class: "flex items-center justify-end gap-2 pt-1",
                    button {
                        r#type: "button",
                        class: "px-4 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground cursor-pointer",
                        onclick: move |_| {
                            open.set(false);
                            on_close.call(());
                        },
                        "Cancel"
                    }
                    button {
                        r#type: "button",
                        disabled: parsed_preview.is_none(),
                        class: "px-4 py-2 rounded-xl bg-primary text-primary-foreground hover:bg-primary/90 text-xs font-semibold cursor-pointer disabled:opacity-50",
                        onclick: move |_| {
                            let raw = pointer_input.peek().trim().to_string();
                            let alias = alias_input.peek().trim().to_string();
                            let alias_opt = (!alias.is_empty()).then_some(alias);
                            let should_enable = *enable_rail.peek();
                            match clink_store::add_debit_connection(&raw, alias_opt.as_deref()) {
                                Ok(entry) => {
                                    if should_enable {
                                        spawn(async move {
                                            settings_store::toggle_payment_rail(rail_ids::CLINK_DEBIT, true).await;
                                        });
                                    }
                                    pointer_input.set(String::new());
                                    alias_input.set(String::new());
                                    open.set(false);
                                    if let Some(cb) = on_added {
                                        cb.call(entry);
                                    }
                                    on_close.call(());
                                }
                                Err(e) => error_msg.set(Some(e)),
                            }
                        },
                        "Connect Debit"
                    }
                }
            }
        }
    }
}
