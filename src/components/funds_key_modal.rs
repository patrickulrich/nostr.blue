//! Compact on-demand modal for setting up or importing the unified 12-word
//! BIP-39 Funds Recovery Phrase (triggered when an external-signer account
//! accesses Cashu / Mostro before configuring a Funds Key).

use crate::components::modal::{DialogDescription, DialogTitle, Modal};
use crate::stores::onboarding::{self, FUNDS_KEY_MODAL_OPEN, FUNDS_SCHEMA_V2};
use dioxus::prelude::*;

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
    let mut mode = use_signal(|| "generate"); // "generate" | "import"
    let mut generated_phrase = use_signal(|| {
        onboarding::generate_funds_mnemonic()
            .map(|m| m.0.clone())
            .unwrap_or_default()
    });
    let mut import_input = use_signal(String::new);
    let mut backup_confirmed = use_signal(|| false);
    let mut busy = use_signal(|| false);
    let mut error = use_signal(|| Option::<String>::None);
    let mut copied = use_signal(|| false);

    let words: Vec<String> = generated_phrase
        .read()
        .split_whitespace()
        .map(str::to_string)
        .collect();

    let close = move |_| {
        *FUNDS_KEY_MODAL_OPEN.write() = false;
        error.set(None);
    };

    let save_phrase = move |_| {
        if *busy.read() {
            return;
        }
        let phrase = if *mode.read() == "generate" {
            if !*backup_confirmed.read() {
                error.set(Some(
                    "Please confirm you have written down your 12-word recovery phrase."
                        .to_string(),
                ));
                return;
            }
            generated_phrase.read().clone()
        } else {
            import_input.read().clone()
        };

        busy.set(true);
        error.set(None);
        spawn(async move {
            match onboarding::store_funds_mnemonic(&phrase) {
                Ok(()) => {
                    onboarding::set_funds_schema_version(FUNDS_SCHEMA_V2);
                    let _ = crate::stores::user_prefs::sidecar::publish_main_now().await;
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
            class: "w-full max-w-lg max-h-[90vh] overflow-y-auto scrollbar-styled p-6 rounded-2xl space-y-4".to_string(),
            DialogTitle { class: "text-xl font-bold text-foreground",
                "Set Up Your Funds Recovery Phrase"
            }
            DialogDescription { class: "text-sm text-muted-foreground",
                "Because your Nostr identity is managed by an external signer (or you haven't created a recovery phrase yet), create or import a single 12-word BIP-39 phrase that recovers both your Cashu ecash wallet and Mostro P2P trades."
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
                    "Generate 12 Words"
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
                    "Import Existing Phrase"
                }
            }

            if *mode.read() == "generate" {
                div { class: "space-y-3",
                    div { class: "grid grid-cols-3 gap-2 p-3 rounded-lg bg-accent/40 border border-border font-mono text-xs",
                        for (idx, word) in words.iter().enumerate() {
                            div {
                                key: "{idx}",
                                class: "flex items-center gap-1.5 px-2 py-1.5 rounded bg-background border border-border/60",
                                span { class: "text-muted-foreground select-none", "{idx + 1}." }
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
                            if *copied.read() { "Copied!" } else { "Copy 12 Words" }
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
                            "I have written down these 12 words safely. They recover my Cashu wallet and Mostro trades independently of my Nostr signer."
                        }
                    }
                }
            } else {
                div { class: "space-y-2",
                    label { class: "block text-xs font-medium text-foreground",
                        "Enter 12 or 24 BIP-39 words separated by spaces"
                    }
                    textarea {
                        class: "w-full h-24 p-3 text-sm font-mono rounded-lg border border-border bg-background text-foreground resize-none",
                        placeholder: "word1 word2 word3 ... word12",
                        value: "{import_input}",
                        oninput: move |evt| import_input.set(evt.value()),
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
                    if *busy.read() { "Saving..." } else { "Save Recovery Phrase" }
                }
            }
        }
    }
}
