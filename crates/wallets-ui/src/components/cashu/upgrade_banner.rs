//! Non-blocking Legacy Wallet → Unified 12-Word BIP-39 Recovery Phrase Banner
//! & Interactive Roll-on-Spend / Sweep Conversion Modal.

use std::collections::HashSet;
use std::time::Duration;

use dioxus::prelude::*;
use nostrblue_protocol::cashu_types::format_cashu_amount;
use nostrblue_ui::toast::{consume_toast, ToastOptions};

use crate::components::icons::KeyIcon;
use crate::components::modal::{DialogDescription, DialogTitle, Modal};
use crate::platform::spawn::spawn_forever_catch_unwind;
use crate::stores::cashu::migration::{
    self, ConversionReport, LegacyWalletCase, MintSweepEstimate,
};
use crate::stores::onboarding::{
    self, ConversionStage, CONVERSION_STAGE, UPGRADE_BANNER_DISMISSED,
};

#[component]
pub fn LegacyWalletUpgradeBanner() -> Element {
    let stage = *CONVERSION_STAGE.read();
    let dismissed = *UPGRADE_BANNER_DISMISSED.read();
    let legacy_case = migration::detect_legacy_conversion_case();
    let mut modal_open = use_signal(|| false);

    let in_progress_resume = matches!(
        stage,
        ConversionStage::Archived | ConversionStage::LocalMigrated | ConversionStage::NostrUpdated
    );

    if !in_progress_resume && (dismissed || legacy_case.is_none()) {
        return rsx! {};
    }

    let Some(case_kind) = legacy_case else {
        return rsx! {};
    };

    let (title, subtitle, cta) = if in_progress_resume {
        (
            "Resume Unified Recovery Phrase Upgrade",
            "A previous wallet upgrade paused partway through. Your funds are safe — resume to finish updating your Nostr backup.",
            "Resume Upgrade",
        )
    } else {
        match case_kind {
            LegacyWalletCase::PromoteMostroOnly => (
                "Unify Your Recovery Phrase",
                "Adopt your existing Mostro recovery phrase as your unified Funds Key so Cashu and Mostro share one backup with zero disruption.",
                "Unify Now",
            ),
            LegacyWalletCase::BothLegacy => (
                "Upgrade to One Unified Recovery Phrase",
                "Adopt your existing Mostro phrase for Cashu too (keeping active trades & reputation intact). Zero-fee mints swap automatically; fee mints roll over at 0 sats fee as you spend.",
                "Review Upgrade",
            ),
            LegacyWalletCase::CashuLegacyOnly => (
                "Upgrade Cashu Wallet to a 24-Word Recovery Phrase",
                "Protect your Cashu wallet and built-in tools with one standard 24-word BIP-39 phrase. Zero-fee mints swap free; fee mints default to zero-fee carryover.",
                "Upgrade Wallet",
            ),
        }
    };

    rsx! {
        div { class: "rounded-xl border border-amber-500/40 bg-amber-500/10 p-4 mb-4 flex flex-col sm:flex-row sm:items-center justify-between gap-3",
            div { class: "space-y-1",
                h4 { class: "text-sm font-semibold text-foreground flex items-center gap-2",
                    KeyIcon { class: "w-4 h-4 text-amber-500 shrink-0".to_string() }
                    "{title}"
                }
                p { class: "text-xs text-muted-foreground", "{subtitle}" }
            }
            div { class: "flex items-center gap-2 shrink-0",
                if !in_progress_resume {
                    button {
                        r#type: "button",
                        class: "px-3 py-1.5 text-xs rounded-lg border border-border hover:bg-accent transition",
                        onclick: move |_| *UPGRADE_BANNER_DISMISSED.write() = true,
                        "Later"
                    }
                }
                button {
                    r#type: "button",
                    class: "px-3.5 py-1.5 text-xs font-semibold rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 transition",
                    onclick: move |_| modal_open.set(true),
                    "{cta}"
                }
            }
        }
        if *modal_open.read() {
            LegacyConversionModal {
                case_kind,
                on_close: move |_| modal_open.set(false),
            }
        }
    }
}

#[component]
fn LegacyConversionModal(case_kind: LegacyWalletCase, on_close: EventHandler<()>) -> Element {
    let open_sig = use_signal(|| true);
    let stage = *CONVERSION_STAGE.read();
    let in_progress_resume = matches!(
        stage,
        ConversionStage::Archived | ConversionStage::LocalMigrated | ConversionStage::NostrUpdated
    );
    let existing_unified = if !in_progress_resume {
        onboarding::load_funds_mnemonic()
    } else {
        None
    };
    let mut use_existing_unified = use_signal(|| existing_unified.is_some());
    #[cfg(feature = "mostro")]
    let existing_mostro = if !in_progress_resume {
        crate::lifecycle::mostro_key_sync_port().and_then(|p| p.stored_mnemonic())
    } else {
        None
    };
    #[cfg(not(feature = "mostro"))]
    let existing_mostro: Option<String> = None;
    let mut use_existing_mostro =
        use_signal(|| existing_unified.is_none() && existing_mostro.is_some());
    let mut mode = use_signal(|| "generate"); // "generate" | "import"
    let generated_phrase = use_signal(|| {
        if in_progress_resume {
            String::new()
        } else {
            onboarding::generate_funds_mnemonic()
                .map(|m| m.0.clone())
                .unwrap_or_default()
        }
    });
    let mut import_input = use_signal(String::new);
    let mut backup_confirmed = use_signal(|| false);
    let mut estimates = use_signal(Vec::<MintSweepEstimate>::new);
    let mut loading_estimates = use_signal(|| true);
    let mut sweep_opt_in = use_signal(HashSet::<String>::new);
    let mut running = use_signal(|| false);
    let mut error = use_signal(|| Option::<String>::None);
    let mut report = use_signal(|| Option::<ConversionReport>::None);
    let toast = consume_toast();

    use_effect(move || {
        if matches!(case_kind, LegacyWalletCase::PromoteMostroOnly) {
            loading_estimates.set(false);
            return;
        }
        spawn(async move {
            let list = migration::estimate_legacy_sweep_fees().await;
            estimates.set(list);
            loading_estimates.set(false);
        });
    });

    let words: Vec<String> = generated_phrase
        .read()
        .split_whitespace()
        .map(str::to_string)
        .collect();
    let generated_word_count = if words.is_empty() { 24 } else { words.len() };

    let run_upgrade = move |_| {
        if *running.peek() {
            return;
        }
        error.set(None);
        running.set(true);

        if !in_progress_resume && matches!(case_kind, LegacyWalletCase::PromoteMostroOnly) {
            let session_gen = crate::stores::auth_store::session_generation();
            let toast_api = toast;
            spawn_forever_catch_unwind("cashu_promote_mostro_mnemonic", async move {
                let outcome = migration::promote_mostro_mnemonic_to_funds_key().await;
                if !crate::stores::auth_store::session_current(session_gen) {
                    return;
                }
                match outcome {
                    Ok(()) => {
                        let mounted = running.try_write().map(|mut w| *w = false).is_ok();
                        if mounted {
                            on_close.call(());
                        } else {
                            toast_api.success(
                                "Unified recovery phrase activated".to_string(),
                                ToastOptions::new().duration(Duration::from_secs(4)),
                            );
                        }
                    }
                    Err(e) => {
                        let mounted = error.try_write().map(|mut w| *w = Some(e.clone())).is_ok();
                        let _ = running.try_write().map(|mut w| *w = false);
                        if !mounted {
                            toast_api.error(
                                format!("Upgrade failed: {e}"),
                                ToastOptions::new().duration(Duration::from_secs(5)),
                            );
                        }
                    }
                }
            });
            return;
        }

        if in_progress_resume {
            let opt_in_mints: Vec<String> = sweep_opt_in.peek().iter().cloned().collect();
            let session_gen = crate::stores::auth_store::session_generation();
            let toast_api = toast;
            spawn_forever_catch_unwind("cashu_resume_legacy_wallet_conversion", async move {
                let outcome = migration::resume_legacy_wallet_conversion(opt_in_mints).await;
                if !crate::stores::auth_store::session_current(session_gen) {
                    return;
                }
                match outcome {
                    Ok(res) => {
                        let bal = res.new_balance_sats;
                        let mounted = report.try_write().map(|mut w| *w = Some(res)).is_ok();
                        let _ = running.try_write().map(|mut w| *w = false);
                        if !mounted {
                            toast_api.success(
                                format!("Wallet upgrade resumed & complete ({bal} sats preserved)"),
                                ToastOptions::new().duration(Duration::from_secs(5)),
                            );
                        }
                    }
                    Err(e) => {
                        let mounted = error.try_write().map(|mut w| *w = Some(e.clone())).is_ok();
                        let _ = running.try_write().map(|mut w| *w = false);
                        if !mounted {
                            toast_api.error(
                                format!("Wallet upgrade resume failed: {e}"),
                                ToastOptions::new().duration(Duration::from_secs(5)),
                            );
                        }
                    }
                }
            });
            return;
        }

        let phrase = if *use_existing_unified.peek() {
            match onboarding::try_load_funds_mnemonic() {
                Ok(Some(m)) => m.0.clone(),
                Ok(None) => {
                    error.set(Some(
                        "Unified recovery phrase not available in secure storage.".to_string(),
                    ));
                    running.set(false);
                    return;
                }
                Err(e) => {
                    error.set(Some(e));
                    running.set(false);
                    return;
                }
            }
        } else if *use_existing_mostro.peek() {
            #[cfg(feature = "mostro")]
            let stored = crate::lifecycle::mostro_key_sync_port().and_then(|p| p.stored_mnemonic());
            #[cfg(not(feature = "mostro"))]
            let stored: Option<String> = None;
            match stored {
                Some(m) => m,
                None => {
                    error.set(Some("Mostro recovery phrase not available".to_string()));
                    running.set(false);
                    return;
                }
            }
        } else if *mode.peek() == "generate" {
            if !*backup_confirmed.peek() {
                error.set(Some(format!(
                    "Confirm you have written down the {} recovery words first.",
                    generated_word_count
                )));
                running.set(false);
                return;
            }
            generated_phrase.peek().clone()
        } else {
            import_input.peek().clone()
        };

        let opt_in_mints: Vec<String> = sweep_opt_in.peek().iter().cloned().collect();
        let session_gen = crate::stores::auth_store::session_generation();
        let toast_api = toast;
        spawn_forever_catch_unwind("cashu_legacy_wallet_conversion", async move {
            let outcome = migration::run_legacy_wallet_conversion(&phrase, opt_in_mints).await;
            if !crate::stores::auth_store::session_current(session_gen) {
                return;
            }
            match outcome {
                Ok(res) => {
                    let bal = res.new_balance_sats;
                    let mounted = report.try_write().map(|mut w| *w = Some(res)).is_ok();
                    let _ = running.try_write().map(|mut w| *w = false);
                    if !mounted {
                        toast_api.success(
                            format!("Wallet upgrade complete ({bal} sats preserved)"),
                            ToastOptions::new().duration(Duration::from_secs(5)),
                        );
                    }
                }
                Err(e) => {
                    let mounted = error.try_write().map(|mut w| *w = Some(e.clone())).is_ok();
                    let _ = running.try_write().map(|mut w| *w = false);
                    if !mounted {
                        toast_api.error(
                            format!("Wallet upgrade failed: {e}"),
                            ToastOptions::new().duration(Duration::from_secs(5)),
                        );
                    }
                }
            }
        });
    };

    rsx! {
        Modal {
            open: open_sig,
            dismissible: !*running.read(),
            on_close: move |_| {
                if !*running.read() {
                    on_close.call(());
                }
            },
            class: "w-full max-w-xl p-6 rounded-2xl space-y-4 max-h-[85vh] overflow-y-auto scrollbar-styled",
            DialogTitle { class: "text-xl font-bold text-foreground",
                if in_progress_resume {
                    "Resume Unified Recovery Phrase Upgrade"
                } else {
                    "Upgrade to Unified Recovery Phrase"
                }
            }
            DialogDescription { class: "text-sm text-muted-foreground",
                "Your legacy Cashu keys are archived safely before cutover so late-arriving NIP-61 nutzaps and previous mint backups remain recoverable."
            }

            if let Some(done) = report.read().as_ref() {
                div { class: "p-4 rounded-lg bg-emerald-500/10 border border-emerald-500/30 space-y-2 text-sm",
                    p { class: "font-semibold text-emerald-600 dark:text-emerald-400",
                        "Upgrade Complete!"
                    }
                    p { class: "text-xs text-muted-foreground",
                        "Balance preserved: {done.new_balance_sats} sats (swap fees paid: {done.total_swap_fees_sats} sats)."
                    }
                    if !done.auto_swapped_mints.is_empty() {
                        p { class: "text-xs text-muted-foreground",
                            "Auto-swapped on {done.auto_swapped_mints.len()} zero-fee mint(s)."
                        }
                    }
                    {
                        let unswept_other: Vec<(String, u64)> =
                            migration::unswept_legacy_totals_by_unit()
                                .into_iter()
                                .filter(|(u, amt)| u != "sat" && *amt > 0)
                                .collect();
                        let unswept_other_str = unswept_other
                            .iter()
                            .map(|(u, amt)| format_cashu_amount(*amt, u))
                            .collect::<Vec<_>>()
                            .join(" · ");
                        rsx! {
                            if done.carried_over_sats > 0 || !unswept_other.is_empty() {
                                p { class: "text-xs text-muted-foreground font-mono tabular-nums",
                                    if done.carried_over_sats > 0 && !unswept_other.is_empty() {
                                        "{format_cashu_amount(done.carried_over_sats, \"sat\")} + {unswept_other_str} carried over at zero fee (rolls onto your unified recovery phrase automatically as you spend, or sweep anytime in Wallet Health)."
                                    } else if done.carried_over_sats > 0 {
                                        "{format_cashu_amount(done.carried_over_sats, \"sat\")} carried over at zero fee (rolls onto your unified recovery phrase automatically as you spend, or sweep anytime in Wallet Health)."
                                    } else {
                                        "{unswept_other_str} carried over at zero fee (rolls onto your unified recovery phrase automatically as you spend, or sweep anytime in Wallet Health)."
                                    }
                                }
                            }
                        }
                    }
                    div { class: "pt-2 flex justify-end",
                        button {
                            r#type: "button",
                            class: "px-4 py-2 text-sm font-semibold rounded-lg bg-primary text-primary-foreground",
                            onclick: move |_| on_close.call(()),
                            "Done"
                        }
                    }
                }
            } else {
                if matches!(case_kind, LegacyWalletCase::PromoteMostroOnly) && !in_progress_resume {
                    p { class: "text-sm text-foreground",
                        "Your account already has a Mostro recovery phrase and no legacy Cashu proofs. Promoting it keeps your Mostro identity, trade index, and reputation 100% untouched while enabling deterministic Cashu recovery under the same phrase."
                    }
                } else {
                    if in_progress_resume {
                        div { class: "p-3 rounded-lg bg-amber-500/10 border border-amber-500/30 space-y-1 text-xs",
                            p { class: "font-semibold text-foreground",
                                "Resuming from Stage 1 Vaulted Recovery Phrase"
                            }
                            p { class: "text-muted-foreground",
                                "Your new unified recovery phrase was already safely vaulted before the previous upgrade paused. Resuming will complete migration strictly using that same vaulted phrase so your Cashu wallet and Nostr backup stay in sync."
                            }
                        }
                    } else {
                        if let Some(ref unified_phrase) = existing_unified {
                            {
                                let unified_wc = unified_phrase.split_whitespace().count();
                                rsx! {
                                    div { class: "p-3 rounded-lg bg-accent/40 border border-border space-y-2",
                                        label { class: "flex items-start gap-2 text-xs text-foreground cursor-pointer",
                                            input {
                                                r#type: "checkbox",
                                                class: "mt-0.5 rounded border-border",
                                                checked: *use_existing_unified.read(),
                                                onchange: move |evt| {
                                                    let checked = evt.checked();
                                                    use_existing_unified.set(checked);
                                                    if checked {
                                                        use_existing_mostro.set(false);
                                                    }
                                                },
                                            }
                                            span {
                                                strong { "Recommended: " }
                                                "Migrate Cashu onto your existing {unified_wc}-word unified Funding Key."
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        if existing_mostro.is_some() && !*use_existing_unified.read() {
                            div { class: "p-3 rounded-lg bg-accent/40 border border-border space-y-2",
                                label { class: "flex items-start gap-2 text-xs text-foreground cursor-pointer",
                                    input {
                                        r#type: "checkbox",
                                        class: "mt-0.5 rounded border-border",
                                        checked: *use_existing_mostro.read(),
                                        onchange: move |evt| use_existing_mostro.set(evt.checked()),
                                    }
                                    span {
                                        strong { "Recommended: " }
                                        "Adopt your existing Mostro phrase so active P2P trades and reputation stay untouched."
                                    }
                                }
                            }
                        }

                        if !*use_existing_unified.read() && !*use_existing_mostro.read() {
                            div { class: "space-y-3",
                                div { class: "flex gap-2 p-1 bg-muted rounded-lg",
                                    button {
                                        r#type: "button",
                                        class: if *mode.read() == "generate" {
                                            "flex-1 py-1.5 text-xs font-medium rounded bg-background text-foreground"
                                        } else {
                                            "flex-1 py-1.5 text-xs font-medium rounded text-muted-foreground"
                                        },
                                        onclick: move |_| mode.set("generate"),
                                        "Generate {generated_word_count} Words"
                                    }
                                    button {
                                        r#type: "button",
                                        class: if *mode.read() == "import" {
                                            "flex-1 py-1.5 text-xs font-medium rounded bg-background text-foreground"
                                        } else {
                                            "flex-1 py-1.5 text-xs font-medium rounded text-muted-foreground"
                                        },
                                        onclick: move |_| mode.set("import"),
                                        "Import Phrase"
                                    }
                                }
                                if *mode.read() == "generate" {
                                    div { class: "grid grid-cols-3 gap-2 p-3 rounded-lg bg-accent/40 border border-border font-mono text-xs",
                                        for (idx, word) in words.iter().enumerate() {
                                            div {
                                                key: "{idx}",
                                                class: "px-2 py-1 rounded bg-background border border-border/60",
                                                span { class: "text-muted-foreground mr-1", "{idx + 1}." }
                                                "{word}"
                                            }
                                        }
                                    }
                                    label { class: "flex items-start gap-2 text-xs text-muted-foreground cursor-pointer",
                                        input {
                                            r#type: "checkbox",
                                            class: "mt-0.5 rounded border-border",
                                            checked: *backup_confirmed.read(),
                                            onchange: move |evt| backup_confirmed.set(evt.checked()),
                                        }
                                        span { "I have written down these {generated_word_count} recovery words safely." }
                                    }
                                } else {
                                    textarea {
                                        class: "w-full h-20 p-2.5 text-xs font-mono rounded-lg border border-border bg-background",
                                        placeholder: "Enter your 12 or 24 BIP-39 recovery words...",
                                        value: "{import_input}",
                                        oninput: move |evt| import_input.set(evt.value()),
                                    }
                                }
                            }
                        }
                    }

                    // Per-mint Roll-on-Spend vs Optional Sweep breakdown
                    div { class: "space-y-2",
                        h4 { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                            "Mint Proof Policy"
                        }
                        if *loading_estimates.read() {
                            p { class: "text-xs text-muted-foreground", "Calculating per-mint fees..." }
                        } else if estimates.read().is_empty() {
                            p { class: "text-xs text-muted-foreground", "No spendable legacy proofs to swap — cutover is instant and free." }
                        } else {
                            div { class: "space-y-2",
                                for est in estimates.read().iter() {
                                    {
                                        let mint_url = est.mint_url.clone();
                                        let is_checked = sweep_opt_in.read().contains(&mint_url);
                                        rsx! {
                                            div {
                                                key: "{mint_url}",
                                                class: "p-2.5 rounded-lg border border-border bg-card flex items-center justify-between gap-2 text-xs",
                                                div { class: "min-w-0",
                                                    p { class: "font-medium truncate text-foreground", "{mint_url}" }
                                                    p { class: "text-muted-foreground",
                                                        "{est.balance_sats} sats ({est.proof_count} proofs)"
                                                    }
                                                }
                                                if est.is_zero_fee {
                                                    span { class: "px-2 py-0.5 rounded bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 font-medium shrink-0",
                                                        "0 sats — Auto-swap"
                                                    }
                                                } else {
                                                    label { class: "flex items-center gap-1.5 shrink-0 cursor-pointer",
                                                        input {
                                                            r#type: "checkbox",
                                                            checked: is_checked,
                                                            onchange: move |evt| {
                                                                let mut set = sweep_opt_in.write();
                                                                if evt.checked() {
                                                                    set.insert(mint_url.clone());
                                                                } else {
                                                                    set.remove(&mint_url);
                                                                }
                                                            },
                                                        }
                                                        span { class: "text-muted-foreground",
                                                            if let Some(fee) = est.estimated_fee_sats {
                                                                if is_checked {
                                                                    "Sweep now ({fee} sats)"
                                                                } else {
                                                                    "Roll on spend (0 fee) — or sweep ({fee} sats)"
                                                                }
                                                            } else if is_checked {
                                                                "Sweep now (fee unknown)"
                                                            } else {
                                                                "Roll on spend (0 fee) — or sweep (fee unknown)"
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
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
                        disabled: *running.read(),
                        onclick: move |_| on_close.call(()),
                        "Cancel"
                    }
                    button {
                        r#type: "button",
                        class: "px-4 py-2 text-sm font-semibold rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 transition",
                        disabled: *running.read(),
                        onclick: run_upgrade,
                        if *running.read() {
                            if in_progress_resume { "Resuming..." } else { "Upgrading..." }
                        } else if in_progress_resume {
                            "Resume Upgrade"
                        } else {
                            "Start Upgrade"
                        }
                    }
                }
            }
        }
    }
}
