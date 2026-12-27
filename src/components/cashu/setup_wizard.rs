use crate::components::icons::{RefreshIcon, WalletIcon};
use crate::stores::cashu;
use dioxus::prelude::*;

const DEFAULT_MINT_URL: &str = "https://mint.minibits.cash/Bitcoin";

#[component]
pub fn CashuSetupWizard(on_complete: EventHandler<()>) -> Element {
    let mut creating = use_signal(|| false);
    let mut error_msg = use_signal(|| None::<String>);

    rsx! {
        div { class: "max-w-2xl mx-auto p-4",
            div { class: "bg-card border border-border/70 rounded-2xl p-8 text-center shadow-xs",
                div { class: "w-14 h-14 rounded-full nb-orb-surface text-blue-500 flex items-center justify-center mx-auto mb-4",
                    WalletIcon { class: "w-6 h-6".to_string() }
                }
                h2 { class: "text-xl font-bold text-foreground mb-2", "Create Cashu Wallet" }
                p { class: "text-sm text-muted-foreground mb-6 max-w-md mx-auto",
                    "Create a new NIP-60 Cashu wallet to store ecash tokens encrypted on your Nostr relays."
                }
                if *creating.read() {
                    div { class: "flex flex-col items-center gap-3 py-4",
                        RefreshIcon { class: "w-6 h-6 text-blue-500 animate-spin".to_string() }
                        p { class: "text-sm text-muted-foreground", "Creating wallet…" }
                    }
                } else if let Some(err) = error_msg.read().clone() {
                    div { class: "p-3.5 bg-destructive/10 border border-destructive/30 rounded-xl text-destructive text-sm mb-4",
                        "{err}"
                    }
                    button {
                        r#type: "button",
                        class: "px-6 py-2.5 bg-blue-500 hover:bg-blue-600 text-white text-sm font-semibold rounded-full shadow-sm shadow-blue-500/25 transition cursor-pointer",
                        onclick: move |_| {
                            error_msg.set(None);
                            creating.set(false);
                        },
                        "Try Again"
                    }
                } else {
                    button {
                        r#type: "button",
                        class: "px-6 py-2.5 bg-gradient-to-br from-blue-500 to-blue-600 hover:from-blue-600 hover:to-blue-700 text-white text-sm font-semibold rounded-full shadow-sm shadow-blue-500/25 transition cursor-pointer",
                        onclick: move |_| {
                            creating.set(true);
                            error_msg.set(None);
                            let session_gen = crate::stores::auth_store::session_generation();
                            crate::platform::spawn::spawn_forever_catch_unwind("cashu_create_wallet", async move {
                                let outcome = cashu::create_wallet(vec![DEFAULT_MINT_URL.to_string()]).await;
                                if !crate::stores::auth_store::session_current(session_gen) {
                                    return;
                                }
                                match outcome {
                                    Ok(_) => {
                                        log::info!("Wallet created successfully");
                                        let _ = error_msg.try_write().map(|mut w| *w = None);
                                        let mounted = creating.try_write().map(|mut w| *w = false).is_ok();
                                        if mounted {
                                            on_complete.call(());
                                        }
                                    }
                                    Err(e) => {
                                        log::error!("Failed to create wallet: {}", e);
                                        let _ = error_msg.try_write().map(|mut w| *w = Some(e));
                                        let _ = creating.try_write().map(|mut w| *w = false);
                                    }
                                }
                            });
                        },
                        "Create Wallet with Default Mint"
                    }
                    p { class: "text-xs text-muted-foreground font-mono mt-4",
                        "Default mint: {DEFAULT_MINT_URL}"
                    }
                    p { class: "text-xs text-muted-foreground mt-1.5",
                        "You can add or remove mints anytime from your wallet."
                    }
                }
            }
        }
    }
}
