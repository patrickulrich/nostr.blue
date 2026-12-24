//! Compact on-demand modal for setting up, importing, or upgrading the unified
//! 24-word post-quantum BIP-39 Funds Recovery Phrase (triggered when an account
//! accesses built-in wallets or upgrades from a legacy 12-word phrase).

use crate::components::modal::{DialogDescription, DialogTitle, Modal};
use crate::stores::onboarding::{self, FUNDS_KEY_MODAL_OPEN};
use crate::utils::zeroize_string::ZeroizeString;
use dioxus::prelude::*;
use zeroize::Zeroize;

#[component]
pub fn FundsKeyModal() -> Element {
    if !*FUNDS_KEY_MODAL_OPEN.read() {
        return rsx! {};
    }
    rsx! {
        FundsKeyModalInner {}
    }
}

#[component]
fn FundsKeyModalInner() -> Element {
    let open_sig = use_signal(|| true);
    let existing_word_count = onboarding::funds_mnemonic_word_count();
    let is_legacy_12_upgrade = existing_word_count == Some(12);
    let mut mode = use_signal(|| "generate"); // "generate" | "import"
    let mut generated_phrase = use_signal(|| {
        onboarding::generate_funds_mnemonic()
            .map(|m| m.0.clone())
            .unwrap_or_default()
    });
    let mut import_input = use_signal(String::new);
    let mut backup_confirmed = use_signal(|| false);
    let mut rotate_mostro = use_signal(|| false);
    let mut busy = use_signal(|| false);
    let mut error = use_signal(|| Option::<String>::None);
    let mut copied = use_signal(|| false);

    // Zeroize mnemonic strings held in modal signals on unmount (`D12`).
    use_drop(move || {
        generated_phrase.write().zeroize();
        import_input.write().zeroize();
    });

    #[cfg(feature = "mostro")]
    let has_mostro_blockers = {
        let active = !crate::stores::mostro::active_trades().is_empty();
        let unclaimed_bonds = crate::stores::mostro::all_trades_for_daemon()
            .into_iter()
            .any(|t| t.status.is_terminal() && t.needs_bond_payout && !t.bond_payout_accepted);
        active || unclaimed_bonds
    };
    #[cfg(not(feature = "mostro"))]
    let has_mostro_blockers = false;

    let words: Vec<String> = generated_phrase
        .read()
        .split_whitespace()
        .map(str::to_string)
        .collect();

    let close = move |_| {
        generated_phrase.write().zeroize();
        import_input.write().zeroize();
        *FUNDS_KEY_MODAL_OPEN.write() = false;
        error.set(None);
    };

    let save_phrase = move |_| {
        if *busy.read() {
            return;
        }
        let phrase = ZeroizeString(if *mode.read() == "generate" {
            if !*backup_confirmed.read() {
                error.set(Some(
                    "Please confirm you have written down your 24-word recovery phrase."
                        .to_string(),
                ));
                return;
            }
            generated_phrase.read().clone()
        } else {
            import_input.read().clone()
        });
        let do_rotate_mostro = *rotate_mostro.read() && !has_mostro_blockers;

        busy.set(true);
        error.set(None);
        spawn(async move {
            let valid = match onboarding::validate_funds_mnemonic(&phrase) {
                Ok(v) => v,
                Err(e) => {
                    error.set(Some(e));
                    busy.set(false);
                    return;
                }
            };
            drop(phrase);
            // `store_funds_mnemonic_with_options` archives prior Cashu, Scruple,
            // and Mostro keys fail-closed (`?`) before replacing `funds_mnemonic`.
            match onboarding::store_funds_mnemonic_with_options(&valid, do_rotate_mostro) {
                Ok(()) => {
                    let target_schema = onboarding::schema_version_for_phrase(&valid);
                    onboarding::set_funds_schema_version(target_schema);
                    if let Err(e) = crate::platform::secure_storage::flush_web_vault().await {
                        log::warn!("FundsKeyModal: web vault flush failed: {e}");
                    }
                    let _ = crate::stores::user_prefs::sidecar::publish_main_now().await;
                    generated_phrase.write().zeroize();
                    import_input.write().zeroize();
                    *FUNDS_KEY_MODAL_OPEN.write() = false;
                    busy.set(false);
                }
                Err(e) => {
                    error.set(Some(e));
                    busy.set(false);
                }
            }
        });
    };

    rsx! {
        Modal {
            open: open_sig,
            dismissible: true,
            on_close: move |_| {
                *FUNDS_KEY_MODAL_OPEN.write() = false;
            },
            class: "w-full max-w-2xl max-h-[90vh] overflow-y-auto scrollbar-styled p-6 rounded-2xl space-y-4".to_string(),
            DialogTitle { class: "text-xl font-bold text-foreground",
                if is_legacy_12_upgrade {
                    "Upgrade to a 24-Word Post-Quantum Funding Key"
                } else {
                    "Set Up Your 24-Word Funds Recovery Phrase"
                }
            }
            DialogDescription { class: "text-sm text-muted-foreground",
                if is_legacy_12_upgrade {
                    "Upgrading from 12 to 24 words unlocks post-quantum Scruple wallets while preserving your Cashu legacy keys and keeping your existing Mostro P2P identity untouched by default."
                } else {
                    "Create or import a single 24-word post-quantum BIP-39 phrase that deterministically recovers your Cashu ecash wallet, Mostro P2P trades, and Scruple wallets (imported 12-word phrases remain supported for Cashu & Mostro)."
                }
            }
            div { class: "flex gap-2 p-1 bg-muted rounded-lg",
                button {
                    r#type: "button",
                    class: if *mode.read() == "generate" {
                        "flex-1 py-2 text-sm font-medium rounded-md bg-background text-foreground shadow-sm"
                    } else {
                        "flex-1 py-2 text-sm font-medium rounded-md text-muted-foreground hover:text-foreground"
                    },
                    onclick: move |_| {
                        mode.set("generate");
                        error.set(None);
                    },
                    "Generate 24 Words"
                }
                button {
                    r#type: "button",
                    class: if *mode.read() == "import" {
                        "flex-1 py-2 text-sm font-medium rounded-md bg-background text-foreground shadow-sm"
                    } else {
                        "flex-1 py-2 text-sm font-medium rounded-md text-muted-foreground hover:text-foreground"
                    },
                    onclick: move |_| {
                        mode.set("import");
                        error.set(None);
                    },
                    "Import 12 / 24 Words"
                }
            }

            if *mode.read() == "generate" {
                div { class: "space-y-3",
                    div { class: "grid grid-cols-2 sm:grid-cols-3 md:grid-cols-4 gap-2 p-3 rounded-lg bg-accent/40 border border-border font-mono text-xs",
                        for (idx, word) in words.iter().enumerate() {
                            div {
                                key: "{idx}",
                                class: "flex items-center gap-1.5 px-2 py-1.5 rounded bg-background border border-border/60",
                                span { class: "text-muted-foreground select-none w-5 text-right", "{idx + 1}." }
                                span { class: "text-foreground font-medium", "{word}" }
                            }
                        }
                    }
                    div { class: "flex items-center justify-between gap-2",
                        button {
                            r#type: "button",
                            class: "px-3 py-1.5 text-xs font-medium rounded-lg border border-border hover:bg-accent transition",
                            onclick: move |_| {
                                let phrase = generated_phrase.read().clone();
                                spawn(async move {
                                    if crate::platform::clipboard::copy_to_clipboard(&phrase).await.is_ok() {
                                        copied.set(true);
                                        crate::platform::timer::sleep_ms(2000).await;
                                        copied.set(false);
                                    }
                                });
                            },
                            if *copied.read() { "Copied!" } else { "Copy 24 Words" }
                        }
                        button {
                            r#type: "button",
                            class: "px-3 py-1.5 text-xs font-medium rounded-lg border border-border hover:bg-accent transition",
                            onclick: move |_| {
                                if let Ok(fresh) = onboarding::generate_funds_mnemonic() {
                                    generated_phrase.set(fresh.0.clone());
                                    backup_confirmed.set(false);
                                }
                            },
                            "Regenerate"
                        }
                    }
                    label { class: "flex items-start gap-2 text-xs text-muted-foreground cursor-pointer",
                        input {
                            r#type: "checkbox",
                            class: "mt-0.5 rounded border-border",
                            checked: *backup_confirmed.read(),
                            onchange: move |evt| backup_confirmed.set(evt.checked()),
                        }
                        span {
                            "I have written down these 24 words safely. They recover my built-in wallets independently of my Nostr signer."
                        }
                    }
                }
            } else {
                div { class: "space-y-2",
                    label { class: "block text-xs font-medium text-foreground",
                        "Enter 12 or 24 BIP-39 words separated by spaces (24 words recommended for post-quantum Scruple support)"
                    }
                    textarea {
                        class: "w-full h-28 p-3 text-sm font-mono rounded-lg border border-border bg-background text-foreground resize-none",
                        placeholder: "word1 word2 word3 ... word24",
                        value: "{import_input}",
                        oninput: move |evt| import_input.set(evt.value()),
                    }
                }
            }

            if is_legacy_12_upgrade && cfg!(feature = "mostro") {
                div { class: "p-3 rounded-xl bg-muted/40 border border-border space-y-2",
                    p { class: "text-xs text-muted-foreground",
                        "By default, your existing Mostro P2P identity, active trades, bonds, and reputation remain preserved on your prior phrase."
                    }
                    label { class: "flex items-start gap-2 text-xs text-foreground cursor-pointer",
                        input {
                            r#type: "checkbox",
                            class: "mt-0.5 rounded border-border",
                            checked: *rotate_mostro.read() && !has_mostro_blockers,
                            disabled: has_mostro_blockers,
                            onchange: move |evt| rotate_mostro.set(evt.checked()),
                        }
                        span {
                            if has_mostro_blockers {
                                "Also rotate Mostro P2P keys to the new 24-word phrase (unavailable while active P2P trades exist)"
                            } else {
                                "Also rotate Mostro P2P keys to the new 24-word phrase (resets Mostro identity & reputation)"
                            }
                        }
                    }
                }
            }

            if let Some(err) = error.read().as_ref() {
                div { class: "p-3 rounded-lg bg-destructive/10 border border-destructive/30 text-destructive text-xs",
                    "{err}"
                }
            }

            div { class: "flex justify-end gap-2 pt-2",
                button {
                    r#type: "button",
                    class: "px-4 py-2 text-sm rounded-lg border border-border hover:bg-accent transition",
                    disabled: *busy.read(),
                    onclick: close,
                    "Cancel"
                }
                button {
                    r#type: "button",
                    class: "px-4 py-2 text-sm font-semibold rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 transition",
                    disabled: *busy.read(),
                    onclick: save_phrase,
                    if *busy.read() {
                        "Saving..."
                    } else if is_legacy_12_upgrade {
                        "Save Upgraded Phrase"
                    } else {
                        "Save Recovery Phrase"
                    }
                }
            }
        }
    }
}
