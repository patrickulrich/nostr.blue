//! Compact on-demand modal for setting up, importing, or upgrading the unified
//! 24-word post-quantum BIP-39 Funds Recovery Phrase (triggered when an account
//! accesses built-in wallets or upgrades from a legacy 12-word phrase).

use crate::components::icons::{AlertTriangleIcon, EyeIcon, EyeOffIcon, RefreshIcon, SpinnerIcon};
use crate::components::modal::{DialogDescription, DialogTitle, Modal};
use crate::stores::onboarding::{self, FUNDS_KEY_MODAL_OPEN};
use crate::stores::ui::sidebar_store::Nip78LoadState;
use crate::utils::zeroize_string::ZeroizeString;
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostrblue_ui::use_stale_guard;
use zeroize::Zeroize;

#[component]
pub fn FundsKeyModal() -> Element {
    if !*FUNDS_KEY_MODAL_OPEN.read() {
        return rsx! {};
    }
    rsx! {
        crate::components::PrivacyLockGate {
            scope: crate::stores::privacy_lock::LockScope::KeyBackup,
            label: Some("Key Backup".to_string()),
            on_cancel: move |_| *FUNDS_KEY_MODAL_OPEN.write() = false,
            FundsKeyModalInner {}
        }
    }
}

#[component]
fn FundsKeyModalInner() -> Element {
    let open_sig = use_signal(|| true);
    let toast = consume_toast();
    let existing_word_count = onboarding::funds_mnemonic_word_count();
    let is_legacy_12_upgrade = existing_word_count == Some(12);
    let has_existing_key = existing_word_count.is_some() || *onboarding::FUNDS_KEY_READY.peek();
    let opened_without_key = !has_existing_key;
    let initial_prefs_unverified = opened_without_key
        && !matches!(
            *crate::stores::user_prefs::USER_PREFS_STATE.peek(),
            Nip78LoadState::Loaded | Nip78LoadState::LoadedDefaults
        );
    let mut mode = use_signal(move || {
        if has_existing_key && !is_legacy_12_upgrade {
            "current"
        } else if initial_prefs_unverified {
            "import"
        } else {
            "generate"
        }
    }); // "current" | "generate" | "import"
    let mut revealed_current_phrase = use_signal(|| Option::<String>::None);
    let reveal_guard = use_stale_guard();
    let mut current_copied = use_signal(|| false);
    let mut generated_phrase = use_signal(|| {
        onboarding::generate_funds_mnemonic()
            .map(|m| m.0.clone())
            .unwrap_or_default()
    });
    let mut import_input = use_signal(String::new);
    let mut reveal_import_words = use_signal(|| false);
    let mut backup_confirmed = use_signal(|| false);
    let mut unverified_generate_override = use_signal(|| false);
    let mut retrying_backup = use_signal(|| false);
    let mut rotate_mostro = use_signal(|| false);
    let mut busy = use_signal(|| false);
    let mut error = use_signal(|| Option::<String>::None);
    let mut copied = use_signal(|| false);

    // Reactively close if a synced Funding Key finishes decrypting from `UserPrefsBlob`
    // while a first-time setup modal is open (never overwrite an existing synced key).
    use_effect(move || {
        let ready = *onboarding::FUNDS_KEY_READY.read();
        if opened_without_key && ready {
            if let Ok(mut cur) = revealed_current_phrase.try_write() {
                if let Some(ref mut s) = *cur {
                    s.zeroize();
                }
                *cur = None;
            }
            if let Ok(mut g) = generated_phrase.try_write() {
                g.zeroize();
            }
            if let Ok(mut imp) = import_input.try_write() {
                imp.zeroize();
            }
            *FUNDS_KEY_MODAL_OPEN.write() = false;
            toast.success(
                "Existing Funding Key restored from your encrypted Nostr backup".to_string(),
                ToastOptions::new(),
            );
        }
    });

    // Zeroize mnemonic strings held in modal signals on unmount (`D12`).
    use_drop(move || {
        if let Ok(mut cur) = revealed_current_phrase.try_write() {
            if let Some(ref mut s) = *cur {
                s.zeroize();
            }
            *cur = None;
        }
        if let Ok(mut g) = generated_phrase.try_write() {
            g.zeroize();
        }
        if let Ok(mut imp) = import_input.try_write() {
            imp.zeroize();
        }
    });

    let prefs_state = crate::stores::user_prefs::USER_PREFS_STATE.read().clone();
    let prefs_checking = opened_without_key
        && matches!(prefs_state, Nip78LoadState::Pending | Nip78LoadState::Loading);
    let prefs_failed = opened_without_key && matches!(prefs_state, Nip78LoadState::Failed(_));

    #[cfg(feature = "mostro")]
    let has_mostro_blockers = *nostrblue_core::lifecycle::MOSTRO_HAS_BLOCKERS.read()
        || crate::routes::mostro_split::has_mostro_blockers_lightweight();
    #[cfg(not(feature = "mostro"))]
    let has_mostro_blockers = false;

    let words: Vec<String> = generated_phrase
        .read()
        .split_whitespace()
        .map(str::to_string)
        .collect();

    let hide_revealed_current = use_callback(move |()| {
        reveal_guard.bump();
        if let Ok(mut cur) = revealed_current_phrase.try_write() {
            if let Some(ref mut s) = *cur {
                s.zeroize();
            }
            *cur = None;
        }
    });

    let close = move |_| {
        hide_revealed_current.call(());
        generated_phrase.write().zeroize();
        import_input.write().zeroize();
        *FUNDS_KEY_MODAL_OPEN.write() = false;
        error.set(None);
    };

    let save_phrase = move |_| {
        if *busy.read() || *mode.peek() == "current" {
            return;
        }
        let phrase = ZeroizeString(if *mode.read() == "generate" {
            let cur_prefs = crate::stores::user_prefs::USER_PREFS_STATE.peek().clone();
            if opened_without_key
                && !matches!(cur_prefs, Nip78LoadState::Loaded | Nip78LoadState::LoadedDefaults)
                && !*unverified_generate_override.read()
            {
                error.set(Some(
                    "Wait for or retry your encrypted backup check, import your existing words, or confirm generating a new phrase."
                        .to_string(),
                ));
                return;
            }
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
            // Re-check secure storage in case `UserPrefsBlob` restored an existing
            // Funding Key in the same tick for a first-time setup modal.
            if opened_without_key
                && matches!(onboarding::try_load_funds_mnemonic(), Ok(Some(_)))
            {
                if let Ok(mut g) = generated_phrase.try_write() {
                    g.zeroize();
                }
                if let Ok(mut imp) = import_input.try_write() {
                    imp.zeroize();
                }
                *FUNDS_KEY_MODAL_OPEN.write() = false;
                busy.set(false);
                return;
            }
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
                    // Re-key any already-active self-custodial wallet engines against the new
                    // Funding Key in a detached root task so backdrop dismissal cannot abort it.
                    let (rekey_tx, rekey_rx) = tokio::sync::oneshot::channel::<()>();
                    crate::platform::spawn::spawn_forever_catch_unwind(
                        "funds_key_modal_rekey_wallets",
                        async move {
                            nostrblue_core::lifecycle::run_vertical_funds_key_changed_hooks().await;
                            let _ = rekey_tx.send(());
                        },
                    );
                    let _ = rekey_rx.await;
                    if let Ok(mut g) = generated_phrase.try_write() {
                        g.zeroize();
                    }
                    if let Ok(mut imp) = import_input.try_write() {
                        imp.zeroize();
                    }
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
                } else if has_existing_key {
                    "Manage Your Funds Recovery Phrase"
                } else {
                    "Set Up Your 24-Word Funds Recovery Phrase"
                }
            }
            DialogDescription { class: "text-sm text-muted-foreground",
                if is_legacy_12_upgrade {
                    "Upgrading from 12 to 24 words unlocks post-quantum Scruple wallets while preserving your Cashu legacy keys, automatically archiving your prior 12-word Spark & Bitcoin Cash phrases for 1-click sweep, and keeping your existing Mostro P2P identity untouched by default."
                } else if has_existing_key {
                    "Reveal and back up your active recovery phrase, or replace it with a newly generated or imported BIP-39 phrase (prior wallet keys are archived automatically)."
                } else {
                    "Create or import a single 24-word post-quantum BIP-39 phrase that deterministically recovers your Spark Bitcoin Lightning wallet, Cashu ecash wallet, Bitcoin Cash wallet, Mostro P2P trades, and Scruple wallets (imported 12-word phrases remain supported for Spark, Cashu, Bitcoin Cash & Mostro)."
                }
            }
            if prefs_checking || *retrying_backup.read() {
                div { class: "p-4 rounded-xl bg-muted/40 border border-border flex items-center gap-3 text-xs text-muted-foreground",
                    SpinnerIcon { class: "w-4 h-4 animate-spin text-primary shrink-0".to_string() }
                    span {
                        "Checking your encrypted Nostr backup for an existing Funding Key so we don't create a duplicate..."
                    }
                }
            } else if prefs_failed {
                div { class: "p-3.5 rounded-xl bg-amber-500/10 border border-amber-500/30 space-y-2.5 text-xs",
                    div { class: "flex items-start gap-2 text-amber-700 dark:text-amber-300",
                        AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                        span {
                            "Could not verify your encrypted Nostr backup yet. Retry the check or import your existing 12/24 words before generating a new phrase."
                        }
                    }
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg bg-amber-600 hover:bg-amber-700 text-white font-semibold transition cursor-pointer",
                        onclick: move |_| {
                            retrying_backup.set(true);
                            error.set(None);
                            spawn(async move {
                                crate::stores::user_prefs::migration::load_preferences().await;
                                onboarding::init_for_active_account();
                                retrying_backup.set(false);
                            });
                        },
                        RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                        span { "Retry Backup Check" }
                    }
                }
            }

            div { class: "flex gap-2 p-1 bg-muted rounded-lg",
                if has_existing_key {
                    button {
                        r#type: "button",
                        class: if *mode.read() == "current" {
                            "flex-1 py-2 text-sm font-medium rounded-md bg-background text-foreground shadow-sm cursor-pointer"
                        } else {
                            "flex-1 py-2 text-sm font-medium rounded-md text-muted-foreground hover:text-foreground cursor-pointer"
                        },
                        onclick: move |_| {
                            mode.set("current");
                            error.set(None);
                        },
                        "Current Phrase"
                    }
                }
                button {
                    r#type: "button",
                    class: if *mode.read() == "generate" {
                        "flex-1 py-2 text-sm font-medium rounded-md bg-background text-foreground shadow-sm cursor-pointer"
                    } else {
                        "flex-1 py-2 text-sm font-medium rounded-md text-muted-foreground hover:text-foreground cursor-pointer"
                    },
                    onclick: move |_| {
                        hide_revealed_current.call(());
                        mode.set("generate");
                        error.set(None);
                    },
                    "Generate 24 Words"
                }
                button {
                    r#type: "button",
                    class: if *mode.read() == "import" {
                        "flex-1 py-2 text-sm font-medium rounded-md bg-background text-foreground shadow-sm cursor-pointer"
                    } else {
                        "flex-1 py-2 text-sm font-medium rounded-md text-muted-foreground hover:text-foreground cursor-pointer"
                    },
                    onclick: move |_| {
                        hide_revealed_current.call(());
                        mode.set("import");
                        error.set(None);
                    },
                    "Import 12 / 24 Words"
                }
            }

            if *mode.read() == "current" {
                div { class: "space-y-3",
                    div { class: "p-3 rounded-xl bg-amber-500/10 border border-amber-500/30 text-xs text-amber-800 dark:text-amber-200 flex items-start gap-2",
                        AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                        span {
                            "Never share these words. Anyone with your recovery phrase can spend funds from your built-in wallets. Revealed words auto-hide after 30 seconds."
                        }
                    }

                    if let Some(ref phrase_str) = *revealed_current_phrase.read() {
                        {
                            let cur_words: Vec<String> = phrase_str
                                .split_whitespace()
                                .map(str::to_string)
                                .collect();
                            rsx! {
                                div { class: "grid grid-cols-2 sm:grid-cols-3 md:grid-cols-4 gap-2 p-3 rounded-lg bg-accent/40 border border-border font-mono text-xs",
                                    for (idx, word) in cur_words.iter().enumerate() {
                                        div {
                                            key: "cur-{idx}",
                                            class: "flex items-center gap-1.5 px-2 py-1.5 rounded bg-background border border-border/60",
                                            span { class: "text-muted-foreground select-none w-5 text-end", "{idx + 1}." }
                                            span { class: "text-foreground font-medium", "{word}" }
                                        }
                                    }
                                }
                            }
                        }
                        div { class: "flex flex-wrap items-center gap-2",
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1.5 px-3 py-1.5 text-xs font-medium rounded-lg border border-border hover:bg-accent transition cursor-pointer",
                                onclick: move |_| hide_revealed_current.call(()),
                                EyeOffIcon { class: "w-3.5 h-3.5".to_string() }
                                "Hide Phrase"
                            }
                            button {
                                r#type: "button",
                                class: "px-3 py-1.5 text-xs font-medium rounded-lg border border-border hover:bg-accent transition cursor-pointer",
                                onclick: move |_| {
                                    if let Some(mut phrase) = revealed_current_phrase.peek().clone() {
                                        spawn(async move {
                                            let res = crate::platform::clipboard::copy_to_clipboard(&phrase).await;
                                            phrase.zeroize();
                                            if res.is_ok() {
                                                current_copied.set(true);
                                                crate::platform::timer::sleep_ms(2000).await;
                                                current_copied.set(false);
                                            }
                                        });
                                    }
                                },
                                if *current_copied.read() { "Copied!" } else { "Copy Recovery Phrase" }
                            }
                        }
                    } else {
                        div { class: "p-5 rounded-xl border border-dashed border-border bg-muted/25 flex flex-col items-center justify-center gap-3 text-center",
                            p { class: "text-xs text-muted-foreground",
                                "Your active {existing_word_count.unwrap_or(24)}-word BIP-39 Funds Recovery Phrase is stored securely on this device."
                            }
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-xl bg-primary text-primary-foreground hover:bg-primary/90 text-xs font-semibold transition cursor-pointer",
                                onclick: move |_| {
                                    error.set(None);
                                    match onboarding::try_load_funds_mnemonic() {
                                        Ok(Some(secret)) => {
                                            let stamp = reveal_guard.bump();
                                            revealed_current_phrase.set(Some(secret.0.clone()));
                                            spawn(async move {
                                                crate::platform::timer::sleep_ms(30_000).await;
                                                if !reveal_guard.is_stale(stamp)
                                                    && let Ok(mut cur) = revealed_current_phrase.try_write()
                                                {
                                                    if let Some(ref mut s) = *cur {
                                                        s.zeroize();
                                                    }
                                                    *cur = None;
                                                }
                                            });
                                        }
                                        Ok(None) => {
                                            error.set(Some("No recovery phrase is stored on this device yet.".to_string()));
                                        }
                                        Err(e) => {
                                            error.set(Some(e));
                                        }
                                    }
                                },
                                EyeIcon { class: "w-3.5 h-3.5".to_string() }
                                "Reveal Recovery Phrase"
                            }
                        }
                    }
                }
            } else if *mode.read() == "generate" {
                if (prefs_checking || prefs_failed) && !*unverified_generate_override.read() {
                    label { class: "flex items-start gap-2 p-3 rounded-lg bg-muted/40 border border-border text-xs text-foreground cursor-pointer",
                        input {
                            r#type: "checkbox",
                            class: "mt-0.5 rounded border-border",
                            checked: *unverified_generate_override.read(),
                            onchange: move |evt| unverified_generate_override.set(evt.checked()),
                        }
                        span {
                            "I'm sure this account doesn't already have a Funding Key on another device and want to generate a brand-new 24-word phrase."
                        }
                    }
                } else {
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
                }
            } else {
                {
                    let raw_import = import_input.read().clone();
                    let has_nsec_paste = raw_import.to_ascii_lowercase().contains("nsec1");
                    let normalized_count = onboarding::normalize_bip39_mnemonic_input(&raw_import)
                        .map(|n| n.split_whitespace().count())
                        .unwrap_or(0);
                    rsx! {
                        div { class: "space-y-2",
                            div { class: "flex items-center justify-between gap-2",
                                label { class: "block text-xs font-medium text-foreground",
                                    "Enter 12 or 24 BIP-39 words (spaces, commas, or numbered lists supported)"
                                }
                                button {
                                    r#type: "button",
                                    class: "text-[11px] font-medium text-primary hover:underline cursor-pointer shrink-0",
                                    onclick: move |_| {
                                        let next = !*reveal_import_words.peek();
                                        reveal_import_words.set(next);
                                    },
                                    if *reveal_import_words.read() { "Hide words" } else { "Show words" }
                                }
                            }
                            if *reveal_import_words.read() {
                                textarea {
                                    class: "w-full h-28 p-3 text-sm font-mono rounded-lg border border-border bg-background text-foreground resize-none",
                                    autocomplete: "off",
                                    autocorrect: "off",
                                    spellcheck: "false",
                                    placeholder: "word1 word2 word3 ... word24",
                                    value: "{import_input}",
                                    oninput: move |evt| {
                                        import_input.set(evt.value());
                                        error.set(None);
                                    },
                                }
                            } else {
                                input {
                                    r#type: "password",
                                    class: "w-full p-3 text-sm font-mono rounded-lg border border-border bg-background text-foreground",
                                    autocomplete: "off",
                                    autocorrect: "off",
                                    spellcheck: "false",
                                    placeholder: "Paste or type 12 or 24 words (masked)",
                                    value: "{import_input}",
                                    oninput: move |evt| {
                                        import_input.set(evt.value());
                                        error.set(None);
                                    },
                                }
                            }
                            if has_nsec_paste {
                                div { class: "p-2.5 rounded-lg bg-destructive/10 border border-destructive/30 text-destructive text-xs flex items-start gap-2",
                                    AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                                    span {
                                        "Blocked: that looks like a Nostr private key (nsec1...). Paste only your 12- or 24-word BIP-39 Funds Recovery Phrase here."
                                    }
                                }
                            } else if normalized_count > 0 {
                                p { class: "text-[11px] text-muted-foreground tabular-nums",
                                    "{normalized_count} word(s) detected (24 words recommended for post-quantum Scruple support)"
                                }
                            }
                        }
                    }
                }
            }

            if *mode.read() != "current" && is_legacy_12_upgrade && cfg!(feature = "mostro") {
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
                    class: "px-4 py-2 text-sm rounded-lg border border-border hover:bg-accent transition cursor-pointer",
                    disabled: *busy.read(),
                    onclick: close,
                    if *mode.read() == "current" { "Done" } else { "Cancel" }
                }
                if *mode.read() != "current" {
                    button {
                        r#type: "button",
                        class: "px-4 py-2 text-sm font-semibold rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 transition cursor-pointer",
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
}
