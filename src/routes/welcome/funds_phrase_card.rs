//! 24-Word Funds Recovery Phrase sub-panel used inside Step 3 of `/welcome`.

use dioxus::prelude::*;

use crate::components::icons::{AlertTriangleIcon, CheckCircleIcon, KeyIcon, RefreshIcon};
use crate::stores::onboarding;
use crate::stores::ui::i18n::tr;
use crate::utils::zeroize_string::ZeroizeString;

use super::state::WelcomeFlowState;

/// Unified 24-word BIP-39 Funding Key panel: displays an already-restored key
/// with reveal/hide/copy, or lets the user generate / import a recovery phrase
/// while guarding against unverified returning-user backups.
#[component]
pub(super) fn FundsPhraseCard(
    state: WelcomeFlowState,
    funding_key_targets: String,
    funds_key_already_ready: bool,
    existing_word_count: usize,
    returning_prefs_unverified: bool,
    mut funds_error: Signal<Option<String>>,
) -> Element {
    let mut funds_mode = state.funds_mode;
    let mut generated_funds_phrase = state.generated_funds_phrase;
    let mut import_funds_input = state.import_funds_input;
    let mut revealed_saved_phrase = state.revealed_saved_phrase;
    let mut funds_backup_checked = state.funds_backup_checked;
    let mut funds_unverified_override = state.funds_unverified_override;
    let mut funds_backup_retrying = state.funds_backup_retrying;
    let mut funds_copied = use_signal(|| false);

    let words: Vec<String> = generated_funds_phrase
        .read()
        .split_whitespace()
        .map(str::to_string)
        .collect();

    rsx! {
        div { class: "rounded-xl border border-border bg-muted/20 p-4 space-y-3",
            div { class: "flex flex-wrap items-center justify-between gap-2",
                div { class: "flex items-center gap-2",
                    KeyIcon { class: "w-4 h-4 text-primary shrink-0" }
                    h3 { class: "text-sm font-bold text-foreground",
                        "24-Word Funds Recovery Phrase"
                    }
                }
                span { class: "text-[11px] font-medium px-2 py-0.5 rounded-full bg-primary/10 text-primary",
                    "{funding_key_targets}"
                }
            }
            if funds_key_already_ready {
                {
                    let saved_words: Vec<String> = revealed_saved_phrase
                        .read()
                        .split_whitespace()
                        .map(str::to_string)
                        .collect();
                    let is_saved_revealed = !saved_words.is_empty();
                    rsx! {
                        div { class: "space-y-3",
                            div { class: "p-3.5 rounded-xl bg-emerald-500/10 border border-emerald-500/30 flex items-start justify-between gap-2.5 text-xs text-emerald-700 dark:text-emerald-300",
                                div { class: "flex items-start gap-2.5",
                                    CheckCircleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                                    div { class: "space-y-0.5",
                                        p { class: "font-semibold",
                                            "Existing {existing_word_count}-word Funding Key saved for your account"
                                        }
                                        p { class: "text-emerald-700/85 dark:text-emerald-300/85",
                                            "Your recovery phrase is safely stored — no new phrase needs to be generated."
                                        }
                                    }
                                }
                                button {
                                    r#type: "button",
                                    class: "shrink-0 px-2.5 py-1 rounded-lg border border-emerald-500/35 bg-background/80 hover:bg-background text-foreground font-medium cursor-pointer",
                                    onclick: move |_| {
                                        let has_revealed = !revealed_saved_phrase.peek().is_empty();
                                        if has_revealed {
                                            revealed_saved_phrase.set(ZeroizeString::default());
                                        } else if let Some(stored) = onboarding::load_funds_mnemonic() {
                                            revealed_saved_phrase.set(stored);
                                        } else {
                                            funds_error.set(Some(
                                                "Unable to read saved Funding Key from secure storage."
                                                    .to_string(),
                                            ));
                                        }
                                    },
                                    if is_saved_revealed { "Hide Phrase" } else { "Reveal Phrase" }
                                }
                            }
                            if is_saved_revealed {
                                div { class: "space-y-2.5",
                                    div { class: "grid grid-cols-2 sm:grid-cols-3 md:grid-cols-4 gap-2 p-3 rounded-xl bg-accent/35 border border-border font-mono text-xs",
                                        for (idx, word) in saved_words.iter().enumerate() {
                                            div {
                                                key: "saved-{idx}",
                                                class: "flex items-center gap-1.5 px-2.5 py-1.5 rounded-lg bg-background border border-border/60",
                                                span { class: "text-muted-foreground select-none w-5 text-right", "{idx + 1}." }
                                                span { class: "font-semibold", "{word}" }
                                            }
                                        }
                                    }
                                    div { class: "flex items-center gap-2",
                                        button {
                                            r#type: "button",
                                            class: "px-3 py-1.5 text-xs font-medium rounded-lg border border-border hover:bg-accent cursor-pointer",
                                            onclick: move |_| {
                                                let p = revealed_saved_phrase.peek().clone();
                                                if !p.is_empty() {
                                                    spawn(async move {
                                                        if crate::platform::clipboard::copy_to_clipboard(&p).await.is_ok() {
                                                            funds_copied.set(true);
                                                            crate::platform::timer::sleep_ms(2000).await;
                                                            funds_copied.set(false);
                                                        }
                                                    });
                                                }
                                            },
                                            if *funds_copied.read() { "{tr(\"common.copied\")}!" } else { "Copy {existing_word_count} Words" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            } else {
                if returning_prefs_unverified {
                    div { class: "p-3.5 rounded-xl bg-amber-500/10 border border-amber-500/30 space-y-2 text-xs",
                        div { class: "flex items-start gap-2 text-amber-700 dark:text-amber-300",
                            AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                            span {
                                "Your encrypted Nostr backup hasn't been verified yet. Check for an existing backup or import your 12/24 words before generating a new phrase."
                            }
                        }
                        button {
                            r#type: "button",
                            disabled: *funds_backup_retrying.read(),
                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg bg-amber-600 hover:bg-amber-700 text-white font-semibold disabled:opacity-50 transition cursor-pointer",
                            onclick: move |_| {
                                funds_backup_retrying.set(true);
                                funds_error.set(None);
                                spawn(async move {
                                    crate::stores::user_prefs::migration::load_preferences().await;
                                    onboarding::init_for_active_account();
                                    funds_backup_retrying.set(false);
                                });
                            },
                            RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                            if *funds_backup_retrying.read() { "Checking..." } else { "Check Encrypted Backup" }
                        }
                    }
                }
                div { class: "flex gap-2 p-1 rounded-lg bg-muted",
                    button {
                        r#type: "button",
                        class: if *funds_mode.read() == "generate" {
                            "flex-1 py-2 text-xs font-semibold rounded-md bg-background text-foreground shadow-sm cursor-pointer"
                        } else {
                            "flex-1 py-2 text-xs font-medium rounded-md text-muted-foreground cursor-pointer"
                        },
                        onclick: move |_| {
                            funds_mode.set("generate");
                            funds_error.set(None);
                            let phrase_empty =
                                generated_funds_phrase.peek().trim().is_empty();
                            if phrase_empty
                                && !matches!(onboarding::try_load_funds_mnemonic(), Ok(Some(_)))
                                && let Ok(fresh) = onboarding::generate_funds_mnemonic()
                            {
                                generated_funds_phrase.set(fresh);
                                funds_backup_checked.set(false);
                            }
                        },
                        "Generate New 24 Words"
                    }
                    button {
                        r#type: "button",
                        class: if *funds_mode.read() == "import" {
                            "flex-1 py-2 text-xs font-semibold rounded-md bg-background text-foreground shadow-sm cursor-pointer"
                        } else {
                            "flex-1 py-2 text-xs font-medium rounded-md text-muted-foreground cursor-pointer"
                        },
                        onclick: move |_| {
                            funds_mode.set("import");
                            funds_error.set(None);
                        },
                        "Import 12 / 24 Words"
                    }
                }

                if *funds_mode.read() == "generate" {
                    if returning_prefs_unverified && !*funds_unverified_override.read() {
                        label { class: "flex items-start gap-2 p-3 rounded-xl bg-muted/40 border border-border text-xs text-foreground cursor-pointer",
                            input {
                                r#type: "checkbox",
                                class: "mt-0.5 rounded border-border",
                                checked: *funds_unverified_override.read(),
                                onchange: move |evt| funds_unverified_override.set(evt.checked()),
                            }
                            span {
                                "I'm sure I don't have an existing Funding Key on another device and want to generate a brand-new 24-word phrase."
                            }
                        }
                    } else {
                        div { class: "space-y-3",
                            div { class: "grid grid-cols-2 sm:grid-cols-3 md:grid-cols-4 gap-2 p-3 rounded-xl bg-accent/35 border border-border font-mono text-xs",
                                for (idx, word) in words.iter().enumerate() {
                                    div {
                                        key: "{idx}",
                                        class: "flex items-center gap-1.5 px-2.5 py-1.5 rounded-lg bg-background border border-border/60",
                                        span { class: "text-muted-foreground select-none w-5 text-right", "{idx + 1}." }
                                        span { class: "font-semibold", "{word}" }
                                    }
                                }
                            }
                            div { class: "flex items-center gap-2",
                                button {
                                    r#type: "button",
                                    class: "px-3 py-1.5 text-xs font-medium rounded-lg border border-border hover:bg-accent cursor-pointer",
                                    onclick: move |_| {
                                        let p = generated_funds_phrase.peek().clone();
                                        spawn(async move {
                                            if crate::platform::clipboard::copy_to_clipboard(&p).await.is_ok() {
                                                funds_copied.set(true);
                                                crate::platform::timer::sleep_ms(2000).await;
                                                funds_copied.set(false);
                                            }
                                        });
                                    },
                                    if *funds_copied.read() { "{tr(\"common.copied\")}!" } else { "Copy 24 Words" }
                                }
                                button {
                                    r#type: "button",
                                    class: "px-3 py-1.5 text-xs font-medium rounded-lg border border-border hover:bg-accent cursor-pointer",
                                    onclick: move |_| {
                                        if let Ok(fresh) = onboarding::generate_funds_mnemonic() {
                                            generated_funds_phrase.set(fresh);
                                            funds_backup_checked.set(false);
                                        }
                                    },
                                    "Regenerate"
                                }
                            }
                            label { class: "flex items-start gap-2 text-xs text-muted-foreground cursor-pointer",
                                input {
                                    r#type: "checkbox",
                                    "data-testid": "welcome-funds-confirm-checkbox",
                                    class: "mt-0.5 rounded border-border",
                                    checked: *funds_backup_checked.read(),
                                    onchange: move |evt| funds_backup_checked.set(evt.checked()),
                                }
                                span { "I have safely backed up my 24-word Funds Recovery Phrase." }
                            }
                        }
                    }
                } else {
                    textarea {
                        class: "w-full h-24 p-3 text-xs font-mono rounded-lg border border-border bg-background resize-none",
                        placeholder: "Enter your existing 12 or 24 BIP-39 words separated by spaces...",
                        value: "{import_funds_input}",
                        oninput: move |evt| import_funds_input.set(ZeroizeString(evt.value())),
                    }
                }
            }
        }
    }
}
