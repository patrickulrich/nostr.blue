//! Settings Tab for `/sparkwallet`:
//! - Auto-Load & Privacy Mode
//! - Hosted Lightning Address management & custom LNURL domain
//! - Key Management: Unified 24-Word Funding Key vs Standalone Imported Key,
//!   0-fee sweep/Lightning-Address migration, and archived legacy Spark key sweep
//! - Encrypted Nostr Backup (NIP-78 / NIP-44)
//! - Leaf Optimization, Unilateral Exit Export, Device-Local API Key Override, Disconnect

use dioxus::prelude::*;
use nostrblue_protocol::nip99_commerce::format_sats_exact;
use nostrblue_protocol::spark_uri::validate_lightning_address_username;
use nostrblue_spark::{
    SparkExitStateExport, SparkExitStateImportResult, SparkExitTxStatus,
    SparkPrepareRecoverFundsResult, SparkRecoverFundsResult, SparkRecoveryMethod,
    SparkRecoverySelection, SparkRecoveryTxKind, SparkRecoveryVerdict,
};
use nostrblue_ui::{Modal, ModalAnchor, ModalBody, ModalSize};
use zeroize::{Zeroize, Zeroizing};

use super::format_relative_ts;
use crate::components::copy_button::CopyButton;
use crate::components::icons::{
    AlertTriangleIcon, BoltIcon, CheckCircleIcon, KeyIcon, RefreshIcon, ShieldIcon,
};
use crate::hooks::use_stale_guard;
use crate::stores::onboarding;
use crate::stores::spark::{
    self, SparkBackupSlotInfo, SparkKeySource, SparkWalletStoreStoreExt, SPARK_WALLET,
};

#[component]
pub fn SparkSettingsTab() -> Element {
    let store = SPARK_WALLET.resolve();
    let prefs = store.prefs().read().clone();
    let key_source = *store.key_source().read();
    let has_standalone = *store.has_standalone_key().read();
    let legacy_count = *store.legacy_spark_mnemonics_count().read();
    let has_nip78_backup = *store.has_nip78_backup().read();
    let has_api_override = *store.has_api_key_override().read();
    let private_mode = *store.private_mode_enabled().read();
    let ln_addr = store.lightning_address().read().clone();
    let balance_sats = *store.balance_sats().read();
    let recoverable_sats = *store.recoverable_funds_sats().read();

    let has_unified = {
        let _tick = *onboarding::FUNDS_KEY_MODAL_OPEN.read();
        onboarding::funds_mnemonic_word_count().is_some()
    };

    let mut busy = use_signal(|| Option::<&'static str>::None);
    let mut feedback = use_signal(|| Option::<Result<String, String>>::None);

    // Key import / migration signals
    let mut import_words = use_signal(|| Zeroizing::new(String::new()));
    let mut transfer_ln_on_migrate = use_signal(|| true);

    // Lightning Address / domain signals
    let mut new_username = use_signal(String::new);
    let mut username_avail = use_signal(|| Option::<Result<bool, String>>::None);
    let mut domain_input = use_signal(|| prefs.custom_lnurl_domain.clone().unwrap_or_default());

    // Automatic deposit claim ceiling inputs
    let mut auto_claim_rate_input =
        use_signal(|| prefs.auto_claim_max_fee_sat_per_vbyte.to_string());
    let mut auto_claim_fixed_input = use_signal(|| {
        prefs
            .auto_claim_max_fee_fixed_sats
            .map(|v| v.to_string())
            .unwrap_or_default()
    });

    // Multi-slot NIP-78 backup discovery
    let mut backup_slots = use_signal(|| Option::<Vec<SparkBackupSlotInfo>>::None);

    // Unilateral exit state, emergency recovery modal, standalone removal modal & API key override
    let mut exit_state_export = use_signal(|| Option::<SparkExitStateExport>::None);
    let mut show_recovery_modal = use_signal(|| false);
    let mut show_remove_standalone_modal = use_signal(|| false);
    let mut api_key_input = use_signal(|| Zeroizing::new(String::new()));

    let avail_guard = use_stale_guard();
    let backup_scan_guard = use_stale_guard();

    // Zeroize sensitive buffers on unmount.
    use_drop(move || {
        if let Ok(mut buf) = import_words.try_write() {
            buf.zeroize();
        }
        if let Ok(mut buf) = api_key_input.try_write() {
            buf.zeroize();
        }
        if let Ok(mut opt) = exit_state_export.try_write() {
            if let Some(ref mut exp) = *opt {
                exp.exit_state.zeroize();
            }
            *opt = None;
        }
    });

    rsx! {
        div { class: "space-y-4",
            if let Some(ref fb) = *feedback.read() {
                match fb {
                    Ok(ok) => rsx! {
                        div { class: "rounded-xl border border-emerald-500/30 bg-emerald-500/10 px-3.5 py-2.5 text-xs text-emerald-700 dark:text-emerald-300",
                            "{ok}"
                        }
                    },
                    Err(err) => rsx! {
                        div { class: "rounded-xl border border-destructive/40 bg-destructive/10 px-3.5 py-2.5 text-xs text-destructive break-words",
                            "{err}"
                        }
                    },
                }
            }

            // ── 1. Startup & Privacy ──
            section { class: "rounded-2xl border border-border bg-card p-4 sm:p-5 space-y-3",
                div { class: "flex items-center gap-2",
                    ShieldIcon { class: "w-4 h-4 text-orange-500".to_string() }
                    h2 { class: "text-sm font-semibold text-foreground",
                        "Startup & Privacy"
                    }
                }

                div { class: "divide-y divide-border/70",
                    label { class: "py-2.5 flex items-start justify-between gap-3 cursor-pointer",
                        div { class: "space-y-0.5",
                            p { class: "text-xs font-medium text-foreground",
                                "Auto-connect Spark Wallet on Sign-In"
                            }
                            p { class: "text-[11px] text-muted-foreground leading-relaxed",
                                "Connect Spark in the background after login so instant zaps, marketplace checkout, and AI payments are immediately ready."
                            }
                        }
                        input {
                            r#type: "checkbox",
                            class: "mt-0.5 rounded border-border",
                            checked: prefs.auto_load,
                            onchange: move |evt| {
                                let v = evt.checked();
                                spark::update_spark_prefs(move |p| p.auto_load = v);
                            },
                        }
                    }

                    label { class: "py-2.5 flex items-start justify-between gap-3 cursor-pointer",
                        div { class: "space-y-0.5",
                            p { class: "text-xs font-medium text-foreground",
                                "Spark Private Mode"
                            }
                            p { class: "text-[11px] text-muted-foreground leading-relaxed",
                                "Hides your Spark public identity from public Spark block explorers."
                            }
                        }
                        input {
                            r#type: "checkbox",
                            class: "mt-0.5 rounded border-border",
                            checked: private_mode,
                            disabled: busy.read().is_some(),
                            onchange: move |evt| {
                                let enabled = evt.checked();
                                busy.set(Some("privacy"));
                                feedback.set(None);
                                spawn(async move {
                                    match spark::set_private_mode(enabled).await {
                                        Ok(()) => feedback.set(Some(Ok(if enabled {
                                            "Spark Private Mode enabled.".to_string()
                                        } else {
                                            "Spark Private Mode disabled.".to_string()
                                        }))),
                                        Err(e) => feedback.set(Some(Err(e))),
                                    }
                                    busy.set(None);
                                });
                            },
                        }
                    }

                    label { class: "py-2.5 flex items-start justify-between gap-3 cursor-pointer",
                        div { class: "space-y-0.5",
                            p { class: "text-xs font-medium text-foreground",
                                "Breez Cloud Real-Time Sync (Optional)"
                            }
                            p { class: "text-[11px] text-muted-foreground leading-relaxed",
                                "Off by default for privacy. When enabled, connects to the Breez real-time sync service to keep wallet state synchronized across devices."
                            }
                        }
                        input {
                            r#type: "checkbox",
                            class: "mt-0.5 rounded border-border",
                            checked: prefs.real_time_sync_enabled,
                            disabled: busy.read().is_some(),
                            onchange: move |evt| {
                                let enabled = evt.checked();
                                busy.set(Some("rt_sync"));
                                feedback.set(None);
                                spark::update_spark_prefs(move |p| p.real_time_sync_enabled = enabled);
                                spawn(async move {
                                    match spark::reconnect_wallet().await {
                                        Ok(()) => feedback.set(Some(Ok(if enabled {
                                            "Enabled Breez cloud real-time sync and reconnected.".to_string()
                                        } else {
                                            "Disabled Breez cloud real-time sync and reconnected.".to_string()
                                        }))),
                                        Err(e) => feedback.set(Some(Err(e))),
                                    }
                                    busy.set(None);
                                });
                            },
                        }
                    }
                }

                // Configurable automatic Bitcoin L1 deposit claim fee ceiling
                div { class: "pt-3 border-t border-border/70 space-y-2.5",
                    div { class: "space-y-0.5",
                        p { class: "text-xs font-medium text-foreground",
                            "Automatic Bitcoin L1 Deposit Claim Ceiling"
                        }
                        p { class: "text-[11px] text-muted-foreground leading-relaxed",
                            "Sets the fee cap for background automatic L1 deposit claims (set rate to 0 for manual approval only). Manual claims always show a live fee preview and let you approve an exact satoshi cap."
                        }
                    }
                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2.5",
                        div { class: "space-y-1",
                            label { class: "text-[11px] font-medium text-foreground block",
                                "Max Auto-Claim Rate (sat/vB)"
                            }
                            input {
                                r#type: "number",
                                min: "0",
                                class: "w-full px-3 py-1.5 rounded-xl border border-border bg-background text-xs font-mono text-foreground",
                                placeholder: "10",
                                value: "{auto_claim_rate_input.read()}",
                                oninput: move |evt| auto_claim_rate_input.set(evt.value()),
                            }
                        }
                        div { class: "space-y-1",
                            label { class: "text-[11px] font-medium text-foreground block",
                                "Optional Flat Cap (sats, overrides rate)"
                            }
                            input {
                                r#type: "number",
                                min: "1",
                                class: "w-full px-3 py-1.5 rounded-xl border border-border bg-background text-xs font-mono text-foreground",
                                placeholder: "Leave empty to use sat/vB rate",
                                value: "{auto_claim_fixed_input.read()}",
                                oninput: move |evt| auto_claim_fixed_input.set(evt.value()),
                            }
                        }
                    }
                    div { class: "flex flex-wrap items-center gap-2",
                        button {
                            r#type: "button",
                            disabled: busy.read().is_some(),
                            class: "px-3.5 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-semibold text-foreground cursor-pointer disabled:opacity-50",
                            onclick: move |_| {
                                let raw_rate = auto_claim_rate_input.peek().trim().to_string();
                                let parsed_rate = match raw_rate.parse::<u64>() {
                                    Ok(v) => v,
                                    Err(_) => {
                                        feedback.set(Some(Err(
                                            "Enter a valid non-negative integer for sat/vB (0 disables auto-claim)."
                                                .to_string(),
                                        )));
                                        return;
                                    }
                                };
                                let raw_fixed = auto_claim_fixed_input.peek().trim().to_string();
                                let parsed_fixed = if raw_fixed.is_empty() {
                                    None
                                } else {
                                    match raw_fixed.parse::<u64>() {
                                        Ok(v) if v > 0 => Some(v),
                                        _ => {
                                            feedback.set(Some(Err(
                                                "Optional flat cap must be a positive satoshi integer, or leave empty."
                                                    .to_string(),
                                            )));
                                            return;
                                        }
                                    }
                                };
                                busy.set(Some("auto_claim_cap"));
                                feedback.set(None);
                                spark::update_spark_prefs(move |p| {
                                    p.auto_claim_max_fee_sat_per_vbyte = parsed_rate;
                                    p.auto_claim_max_fee_fixed_sats = parsed_fixed;
                                });
                                spawn(async move {
                                    match spark::reconnect_wallet().await {
                                        Ok(()) => {
                                            let summary = if let Some(fixed) = parsed_fixed {
                                                format!("Saved automatic deposit claim cap ({fixed} sats flat) and applied.")
                                            } else if parsed_rate == 0 {
                                                "Disabled automatic deposit claims (manual approval required) and applied.".to_string()
                                            } else {
                                                format!("Saved automatic deposit claim cap ({parsed_rate} sat/vB) and applied.")
                                            };
                                            feedback.set(Some(Ok(summary)));
                                        }
                                        Err(e) => feedback.set(Some(Err(e))),
                                    }
                                    busy.set(None);
                                });
                            },
                            if *busy.read() == Some("auto_claim_cap") { "Applying…" } else { "Save & Apply" }
                        }
                    }
                }
            }

            // ── 2. Hosted Lightning Address ──
            section { class: "rounded-2xl border border-border bg-card p-4 sm:p-5 space-y-3.5",
                div { class: "flex items-center gap-2",
                    BoltIcon { class: "w-4 h-4 text-orange-500".to_string() }
                    h2 { class: "text-sm font-semibold text-foreground",
                        "Hosted Lightning Address"
                    }
                }

                if let Some(ref addr) = ln_addr {
                    div { class: "flex flex-wrap items-center justify-between gap-2 rounded-xl border border-border bg-muted/25 px-3 py-2",
                        span { class: "text-xs font-mono font-semibold text-foreground break-all",
                            "{addr.lightning_address}"
                        }
                        CopyButton {
                            value: addr.lightning_address.clone(),
                            label: Some("Copy".to_string()),
                            icon: true,
                        }
                    }
                    div { class: "flex flex-wrap items-center gap-2",
                        {
                            let a = addr.lightning_address.clone();
                            rsx! {
                                button {
                                    r#type: "button",
                                    disabled: busy.read().is_some(),
                                    class: "px-3.5 py-2 rounded-xl bg-orange-600 hover:bg-orange-700 text-white text-xs font-semibold transition cursor-pointer disabled:opacity-50",
                                    onclick: move |_| {
                                        let target = a.clone();
                                        busy.set(Some("pub_ln"));
                                        feedback.set(None);
                                        spawn(async move {
                                            match spark::publish_lightning_address_to_nostr(&target).await {
                                                Ok(p) => feedback.set(Some(Ok(format!(
                                                    "Published {p} to Nostr profile (kind:0 lud16 + NIP-A3)."
                                                )))),
                                                Err(e) => feedback.set(Some(Err(e))),
                                            }
                                            busy.set(None);
                                        });
                                    },
                                    if *busy.read() == Some("pub_ln") { "Publishing…" } else { "Publish to Nostr Profile" }
                                }
                            }
                        }
                        button {
                            r#type: "button",
                            disabled: busy.read().is_some(),
                            class: "px-3 py-2 rounded-xl bg-destructive/10 text-destructive hover:bg-destructive/20 text-xs font-semibold transition cursor-pointer disabled:opacity-50",
                            onclick: move |_| {
                                busy.set(Some("del_ln"));
                                feedback.set(None);
                                spawn(async move {
                                    match spark::delete_lightning_address().await {
                                        Ok(()) => feedback.set(Some(Ok("Removed hosted Lightning Address.".to_string()))),
                                        Err(e) => feedback.set(Some(Err(e))),
                                    }
                                    busy.set(None);
                                });
                            },
                            if *busy.read() == Some("del_ln") { "Removing…" } else { "Release Address" }
                        }
                    }
                } else {
                    div { class: "flex flex-wrap gap-2",
                        input {
                            r#type: "text",
                            class: "flex-1 min-w-[160px] px-3 py-2 rounded-xl border border-border bg-background text-xs font-mono text-foreground",
                            placeholder: "Choose username…",
                            value: "{new_username.read()}",
                            oninput: move |evt| {
                                let v = evt.value();
                                new_username.set(v.clone());
                                let stamp = avail_guard.bump();
                                let trimmed = v.trim().to_string();
                                if trimmed.is_empty() {
                                    username_avail.set(None);
                                    return;
                                }
                                match validate_lightning_address_username(&trimmed) {
                                    Err(err) => username_avail.set(Some(Err(err))),
                                    Ok(clean) => {
                                        spawn(async move {
                                            crate::platform::timer::sleep_ms(350).await;
                                            if avail_guard.is_stale(stamp) {
                                                return;
                                            }
                                            let res = spark::check_lightning_address_available(&clean).await;
                                            if !avail_guard.is_stale(stamp) {
                                                username_avail.set(Some(res));
                                            }
                                        });
                                    }
                                }
                            },
                        }
                        button {
                            r#type: "button",
                            disabled: busy.read().is_some() || !matches!(*username_avail.read(), Some(Ok(true))),
                            class: "px-4 py-2 rounded-xl bg-orange-600 hover:bg-orange-700 text-white text-xs font-semibold cursor-pointer disabled:opacity-50",
                            onclick: move |_| {
                                let raw = new_username.peek().trim().to_string();
                                busy.set(Some("claim_ln"));
                                feedback.set(None);
                                spawn(async move {
                                    match spark::register_lightning_address(&raw, None).await {
                                        Ok(info) => {
                                            new_username.set(String::new());
                                            username_avail.set(None);
                                            feedback.set(Some(Ok(format!("Claimed {}!", info.lightning_address))));
                                        }
                                        Err(e) => feedback.set(Some(Err(e))),
                                    }
                                    busy.set(None);
                                });
                            },
                            if *busy.read() == Some("claim_ln") { "Claiming…" } else { "Claim" }
                        }
                    }
                    if let Some(ref st) = *username_avail.read() {
                        match st {
                            Ok(true) => rsx! {
                                p { class: "text-[11px] text-emerald-600 dark:text-emerald-400", "Username is available" }
                            },
                            Ok(false) => rsx! {
                                p { class: "text-[11px] text-destructive", "Username is already taken" }
                            },
                            Err(e) => rsx! {
                                p { class: "text-[11px] text-destructive", "{e}" }
                            },
                        }
                    }
                }

                // Optional custom LNURL domain
                div { class: "pt-3 border-t border-border/70 space-y-1.5",
                    label { class: "text-xs font-medium text-foreground block",
                        "Custom LNURL Domain (optional — defaults to breez.tips)"
                    }
                    div { class: "flex gap-2",
                        input {
                            r#type: "text",
                            class: "flex-1 px-3 py-1.5 rounded-xl border border-border bg-background text-xs font-mono text-foreground",
                            placeholder: "breez.tips",
                            value: "{domain_input.read()}",
                            oninput: move |evt| domain_input.set(evt.value()),
                        }
                        button {
                            r#type: "button",
                            class: "px-3 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground cursor-pointer",
                            onclick: move |_| {
                                let d = domain_input.peek().trim().to_string();
                                let val = (!d.is_empty()).then_some(d);
                                spark::update_spark_prefs(move |p| p.custom_lnurl_domain = val);
                                feedback.set(Some(Ok("Saved LNURL domain preference (reconnect to apply).".to_string())));
                            },
                            "Save Domain"
                        }
                    }
                }
            }

            // ── 3. Key Management (Unified 24-Word Funding Key vs Import Your Own Key) ──
            section { class: "rounded-2xl border border-border bg-card p-4 sm:p-5 space-y-4",
                div { class: "flex flex-wrap items-center justify-between gap-2",
                    div { class: "flex items-center gap-2",
                        KeyIcon { class: "w-4 h-4 text-orange-500".to_string() }
                        h2 { class: "text-sm font-semibold text-foreground",
                            "Key Management & Recovery"
                        }
                    }
                    button {
                        r#type: "button",
                        class: "px-3 py-1.5 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium text-foreground cursor-pointer",
                        onclick: move |_| {
                            *onboarding::FUNDS_KEY_MODAL_OPEN.write() = true;
                        },
                        "Manage 24-Word Funding Key"
                    }
                }

                // Active key source switcher
                div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2.5",
                    button {
                        r#type: "button",
                        disabled: busy.read().is_some() || !has_unified || key_source == SparkKeySource::UnifiedFundingKey,
                        class: if key_source == SparkKeySource::UnifiedFundingKey {
                            "p-3 rounded-xl border-2 border-orange-500 bg-orange-500/8 text-left space-y-1 cursor-default"
                        } else {
                            "p-3 rounded-xl border border-border bg-background hover:bg-accent text-left space-y-1 transition cursor-pointer disabled:opacity-50"
                        },
                        onclick: move |_| {
                            busy.set(Some("switch_unified"));
                            feedback.set(None);
                            spawn(async move {
                                match spark::switch_key_source(SparkKeySource::UnifiedFundingKey).await {
                                    Ok(()) => feedback.set(Some(Ok("Switched to Unified 24-Word Funding Key.".to_string()))),
                                    Err(e) => feedback.set(Some(Err(e))),
                                }
                                busy.set(None);
                            });
                        },
                        div { class: "flex items-center justify-between gap-2",
                            span { class: "text-xs font-semibold text-foreground", "Unified 24-Word Funding Key" }
                            if key_source == SparkKeySource::UnifiedFundingKey {
                                span { class: "text-[10px] font-semibold px-1.5 py-0.5 rounded bg-orange-600 text-white", "Active" }
                            }
                        }
                        p { class: "text-[11px] text-muted-foreground",
                            if has_unified { "Shared across Cashu, BCH, Scruple & Spark." } else { "Not set up yet." }
                        }
                    }

                    button {
                        r#type: "button",
                        disabled: busy.read().is_some() || !has_standalone || key_source == SparkKeySource::StandaloneImported,
                        class: if key_source == SparkKeySource::StandaloneImported {
                            "p-3 rounded-xl border-2 border-orange-500 bg-orange-500/8 text-left space-y-1 cursor-default"
                        } else {
                            "p-3 rounded-xl border border-border bg-background hover:bg-accent text-left space-y-1 transition cursor-pointer disabled:opacity-50"
                        },
                        onclick: move |_| {
                            busy.set(Some("switch_standalone"));
                            feedback.set(None);
                            spawn(async move {
                                match spark::switch_key_source(SparkKeySource::StandaloneImported).await {
                                    Ok(()) => feedback.set(Some(Ok("Switched to Imported Standalone Spark Key.".to_string()))),
                                    Err(e) => feedback.set(Some(Err(e))),
                                }
                                busy.set(None);
                            });
                        },
                        div { class: "flex items-center justify-between gap-2",
                            span { class: "text-xs font-semibold text-foreground", "Imported Standalone Key" }
                            if key_source == SparkKeySource::StandaloneImported {
                                span { class: "text-[10px] font-semibold px-1.5 py-0.5 rounded bg-orange-600 text-white", "Active" }
                            }
                        }
                        p { class: "text-[11px] text-muted-foreground",
                            if has_standalone { "Custom BIP-39 phrase saved in secure vault." } else { "Import your own 12/24-word phrase below." }
                        }
                    }
                }

                // One-click zero-fee sweep & Lightning Address migration (Standalone -> Unified)
                if has_unified && has_standalone {
                    div { class: "rounded-xl border border-orange-500/30 bg-orange-500/8 p-3.5 space-y-2.5",
                        p { class: "text-xs font-semibold text-foreground",
                            "Consolidate into Unified 24-Word Funding Key"
                        }
                        p { class: "text-[11px] text-muted-foreground leading-relaxed",
                            "Sweep your entire standalone Spark balance into your Unified Funding Key at zero fee, and optionally transfer your hosted Lightning Address."
                        }
                        label { class: "flex items-center gap-2 text-xs text-foreground cursor-pointer",
                            input {
                                r#type: "checkbox",
                                class: "rounded border-border",
                                checked: *transfer_ln_on_migrate.read(),
                                onchange: move |evt| transfer_ln_on_migrate.set(evt.checked()),
                            }
                            span { "Also transfer hosted Lightning Address to Unified Key" }
                        }
                        div { class: "flex flex-wrap items-center gap-2",
                            button {
                                r#type: "button",
                                disabled: busy.read().is_some(),
                                class: "px-3.5 py-2 rounded-xl bg-orange-600 hover:bg-orange-700 text-white text-xs font-semibold cursor-pointer disabled:opacity-50",
                                onclick: move |_| {
                                    let xfer = *transfer_ln_on_migrate.peek();
                                    busy.set(Some("migrate"));
                                    feedback.set(None);
                                    spawn(async move {
                                        let res = spark::migrate_standalone_to_unified(xfer).await;
                                        feedback.set(Some(res));
                                        busy.set(None);
                                    });
                                },
                                if *busy.read() == Some("migrate") { "Sweeping & Migrating…" } else { "Sweep & Migrate to Unified Key" }
                            }
                            button {
                                r#type: "button",
                                disabled: busy.read().is_some(),
                                class: "px-3 py-2 rounded-xl bg-destructive/10 text-destructive hover:bg-destructive/20 text-xs font-semibold cursor-pointer disabled:opacity-50",
                                onclick: move |_| {
                                    feedback.set(None);
                                    show_remove_standalone_modal.set(true);
                                },
                                "Remove Standalone Key"
                            }
                        }
                    }
                }

                // Import / Replace Standalone Key
                div { class: "pt-3 border-t border-border/70 space-y-2",
                    label { class: "text-xs font-medium text-foreground block",
                        "Import Your Own Spark Key (12 or 24 BIP-39 words)"
                    }
                    textarea {
                        class: "w-full h-20 p-2.5 rounded-xl border border-border bg-background text-xs font-mono text-foreground resize-none",
                        placeholder: "word1 word2 word3 …",
                        value: "{import_words.read().as_str()}",
                        oninput: move |evt| import_words.set(Zeroizing::new(evt.value())),
                    }
                    button {
                        r#type: "button",
                        disabled: busy.read().is_some() || import_words.read().trim().is_empty(),
                        class: "px-3.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-semibold text-foreground cursor-pointer disabled:opacity-50",
                        onclick: move |_| {
                            let phrase = Zeroizing::new(import_words.peek().as_str().to_string());
                            busy.set(Some("import_key"));
                            feedback.set(None);
                            spawn(async move {
                                match spark::import_standalone_mnemonic(phrase.as_str()).await {
                                    Ok(()) => {
                                        if let Ok(mut buf) = import_words.try_write() {
                                            buf.zeroize();
                                        }
                                        feedback.set(Some(Ok("Imported standalone Spark key and connected.".to_string())));
                                    }
                                    Err(e) => feedback.set(Some(Err(e))),
                                }
                                busy.set(None);
                            });
                        },
                        if *busy.read() == Some("import_key") { "Importing…" } else { "Import & Switch to Standalone Key" }
                    }
                }

                // Archived superseded Funding Keys (`legacy_spark_mnemonics`)
                if legacy_count > 0 {
                    div { class: "pt-3 border-t border-border/70 space-y-2",
                        p { class: "text-xs font-semibold text-foreground",
                            "Archived Previous Spark Keys ({legacy_count})"
                        }
                        p { class: "text-[11px] text-muted-foreground",
                            "When you upgraded or replaced your Funding Key, prior Spark keys were archived automatically so you can sweep any remaining sats at zero fee."
                        }
                        div { class: "space-y-1.5",
                            for idx in 0..legacy_count {
                                div {
                                    key: "{idx}",
                                    class: "flex items-center justify-between gap-2 rounded-xl border border-border bg-muted/20 px-3 py-2 text-xs",
                                    span { class: "font-medium text-foreground", "Archived Key #{idx + 1}" }
                                    button {
                                        r#type: "button",
                                        disabled: busy.read().is_some(),
                                        class: "px-3 py-1.5 rounded-lg bg-orange-600 hover:bg-orange-700 text-white text-[11px] font-semibold cursor-pointer disabled:opacity-50",
                                        onclick: move |_| {
                                            busy.set(Some("sweep_legacy"));
                                            feedback.set(None);
                                            spawn(async move {
                                                match spark::sweep_legacy_spark_mnemonic(idx).await {
                                                    Ok(0) => feedback.set(Some(Ok(format!(
                                                        "Archived key #{} has 0 sats remaining.",
                                                        idx + 1
                                                    )))),
                                                    Ok(swept) => feedback.set(Some(Ok(format!(
                                                        "Swept {} (0 fee) from archived key #{}!",
                                                        format_sats_exact(swept),
                                                        idx + 1
                                                    )))),
                                                    Err(e) => feedback.set(Some(Err(e))),
                                                }
                                                busy.set(None);
                                            });
                                        },
                                        if *busy.read() == Some("sweep_legacy") { "Sweeping…" } else { "Scan & Sweep" }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // ── 4. Encrypted Nostr Backup (NIP-78 / NIP-44) ──
            section { class: "rounded-2xl border border-border bg-card p-4 sm:p-5 space-y-3",
                div { class: "flex flex-wrap items-center justify-between gap-2",
                    h2 { class: "text-sm font-semibold text-foreground",
                        "Encrypted Nostr Backup (NIP-78 / NIP-44)"
                    }
                    if has_nip78_backup {
                        span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 text-[11px] font-medium",
                            CheckCircleIcon { class: "w-3 h-3".to_string() }
                            "Backup Found on Relays"
                        }
                    }
                }
                p { class: "text-xs text-muted-foreground leading-relaxed",
                    "Optionally publish a strictly NIP-44 self-encrypted backup of your active Spark recovery phrase to your Nostr relays so only your Nostr key can decrypt and restore it on another device."
                }
                div { class: "flex flex-wrap items-center gap-2",
                    button {
                        r#type: "button",
                        disabled: busy.read().is_some(),
                        class: "px-3.5 py-2 rounded-xl bg-orange-600 hover:bg-orange-700 text-white text-xs font-semibold cursor-pointer disabled:opacity-50",
                        onclick: move |_| {
                            busy.set(Some("pub_backup"));
                            feedback.set(None);
                            spawn(async move {
                                match spark::publish_nip78_backup().await {
                                    Ok(()) => feedback.set(Some(Ok("Published NIP-44 self-encrypted Spark backup to Nostr relays.".to_string()))),
                                    Err(e) => feedback.set(Some(Err(e))),
                                }
                                busy.set(None);
                            });
                        },
                        if *busy.read() == Some("pub_backup") { "Encrypting & Publishing…" } else { "Publish Encrypted Backup" }
                    }
                    button {
                        r#type: "button",
                        disabled: busy.read().is_some(),
                        class: "px-3.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground cursor-pointer disabled:opacity-50",
                        onclick: move |_| {
                            busy.set(Some("restore_backup"));
                            feedback.set(None);
                            spawn(async move {
                                match spark::restore_from_nip78_backup().await {
                                    Ok(()) => feedback.set(Some(Ok("Restored Spark wallet from encrypted Nostr backup.".to_string()))),
                                    Err(e) => feedback.set(Some(Err(e))),
                                }
                                busy.set(None);
                            });
                        },
                        if *busy.read() == Some("restore_backup") { "Restoring…" } else { "Restore Latest Backup" }
                    }
                    button {
                        r#type: "button",
                        disabled: busy.read().is_some(),
                        class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground cursor-pointer disabled:opacity-50",
                        onclick: move |_| {
                            let stamp = backup_scan_guard.bump();
                            busy.set(Some("scan_backups"));
                            feedback.set(None);
                            spawn(async move {
                                match spark::list_nip78_backup_slots().await {
                                    Ok(slots) => {
                                        if !backup_scan_guard.is_stale(stamp) {
                                            backup_slots.set(Some(slots));
                                        }
                                    }
                                    Err(e) => {
                                        if !backup_scan_guard.is_stale(stamp) {
                                            feedback.set(Some(Err(e)));
                                        }
                                    }
                                }
                                if !backup_scan_guard.is_stale(stamp) {
                                    busy.set(None);
                                }
                            });
                        },
                        RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                        if *busy.read() == Some("scan_backups") { "Scanning Slots…" } else { "Scan Backup Slots" }
                    }
                    if has_nip78_backup {
                        button {
                            r#type: "button",
                            disabled: busy.read().is_some(),
                            class: "px-3.5 py-2 rounded-xl bg-destructive/10 text-destructive hover:bg-destructive/20 text-xs font-semibold cursor-pointer disabled:opacity-50",
                            onclick: move |_| {
                                busy.set(Some("delete_backup"));
                                feedback.set(None);
                                spawn(async move {
                                    match spark::delete_nip78_backup(None).await {
                                        Ok(()) => {
                                            backup_slots.set(None);
                                            feedback.set(Some(Ok(
                                                "Published deletion tombstone for your primary encrypted Spark backup slot.".to_string()
                                            )));
                                        }
                                        Err(e) => feedback.set(Some(Err(e))),
                                    }
                                    busy.set(None);
                                });
                            },
                            if *busy.read() == Some("delete_backup") { "Deleting…" } else { "Delete Primary Backup" }
                        }
                    }
                }

                if let Some(ref slots) = *backup_slots.read() {
                    if slots.is_empty() {
                        p { class: "text-[11px] text-muted-foreground",
                            "No active encrypted Spark backup slots found on your relays."
                        }
                    } else {
                        div { class: "pt-2 border-t border-border/70 space-y-2",
                            p { class: "text-[11px] font-medium text-muted-foreground",
                                "Active Encrypted Backup Slots ({slots.len()})"
                            }
                            for slot in slots.iter() {
                                {
                                    let restore_tag = slot.d_tag.clone();
                                    let delete_tag = slot.d_tag.clone();
                                    rsx! {
                                        div {
                                            key: "{slot.d_tag}",
                                            class: "rounded-xl border border-border bg-muted/20 px-3 py-2 flex flex-wrap items-center justify-between gap-2 text-xs",
                                            div { class: "min-w-0 space-y-0.5",
                                                div { class: "flex items-center gap-1.5",
                                                    span { class: "font-mono text-[11px] text-foreground break-all",
                                                        "{slot.d_tag}"
                                                    }
                                                    if slot.is_primary_slot {
                                                        span { class: "px-1.5 py-0.5 rounded bg-orange-500/12 text-orange-700 dark:text-orange-300 text-[10px] font-semibold shrink-0",
                                                            "Primary"
                                                        }
                                                    } else {
                                                        span { class: "px-1.5 py-0.5 rounded bg-muted text-muted-foreground text-[10px] font-medium shrink-0",
                                                            "Legacy Slot"
                                                        }
                                                    }
                                                }
                                                p { class: "text-[11px] text-muted-foreground",
                                                    "Updated {format_relative_ts(slot.created_at)}"
                                                }
                                            }
                                            div { class: "flex items-center gap-1.5 shrink-0",
                                                button {
                                                    r#type: "button",
                                                    disabled: busy.read().is_some(),
                                                    class: "px-2.5 py-1.5 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-medium text-foreground cursor-pointer disabled:opacity-50",
                                                    onclick: move |_| {
                                                        let tag = restore_tag.clone();
                                                        busy.set(Some("restore_slot"));
                                                        feedback.set(None);
                                                        spawn(async move {
                                                            match spark::restore_from_nip78_backup_slot(Some(&tag)).await {
                                                                Ok(()) => feedback.set(Some(Ok(format!(
                                                                    "Restored Spark wallet from backup slot {tag}."
                                                                )))),
                                                                Err(e) => feedback.set(Some(Err(e))),
                                                            }
                                                            busy.set(None);
                                                        });
                                                    },
                                                    "Restore"
                                                }
                                                button {
                                                    r#type: "button",
                                                    disabled: busy.read().is_some(),
                                                    class: "px-2.5 py-1.5 rounded-lg bg-destructive/10 text-destructive hover:bg-destructive/20 text-[11px] font-semibold cursor-pointer disabled:opacity-50",
                                                    onclick: move |_| {
                                                        let tag = delete_tag.clone();
                                                        busy.set(Some("delete_slot"));
                                                        feedback.set(None);
                                                        spawn(async move {
                                                            match spark::delete_nip78_backup(Some(&tag)).await {
                                                                Ok(()) => {
                                                                    let existing_slots = backup_slots.peek().clone();
                                                                    if let Some(mut list) = existing_slots {
                                                                        list.retain(|s| s.d_tag != tag);
                                                                        backup_slots.set(Some(list));
                                                                    }
                                                                    feedback.set(Some(Ok(format!(
                                                                        "Deleted encrypted Spark backup slot {tag}."
                                                                    ))));
                                                                }
                                                                Err(e) => feedback.set(Some(Err(e))),
                                                            }
                                                            busy.set(None);
                                                        });
                                                    },
                                                    "Delete"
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

            // ── 5. Maintenance, Unilateral Exit & Device-Local API Key ──
            section { class: "rounded-2xl border border-border bg-card p-4 sm:p-5 space-y-4",
                h2 { class: "text-sm font-semibold text-foreground",
                    "Maintenance, Self-Custody & Local API Key"
                }

                div { class: "flex flex-wrap items-center gap-2",
                    button {
                        r#type: "button",
                        disabled: busy.read().is_some(),
                        class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground cursor-pointer disabled:opacity-50",
                        onclick: move |_| {
                            busy.set(Some("optimize"));
                            feedback.set(None);
                            spawn(async move {
                                match spark::optimize_leaves().await {
                                    Ok(rounds) => feedback.set(Some(Ok(format!(
                                        "Leaf optimization finished ({rounds} round(s))."
                                    )))),
                                    Err(e) => feedback.set(Some(Err(e))),
                                }
                                busy.set(None);
                            });
                        },
                        RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                        if *busy.read() == Some("optimize") { "Optimizing Leaves…" } else { "Optimize Leaves" }
                    }

                    button {
                        r#type: "button",
                        disabled: busy.read().is_some(),
                        class: "px-3.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground cursor-pointer disabled:opacity-50",
                        onclick: move |_| {
                            busy.set(Some("exit_export"));
                            feedback.set(None);
                            spawn(async move {
                                match spark::export_unilateral_exit_state().await {
                                    Ok(export) => exit_state_export.set(Some(export)),
                                    Err(e) => feedback.set(Some(Err(e))),
                                }
                                busy.set(None);
                            });
                        },
                        if *busy.read() == Some("exit_export") { "Exporting…" } else { "Export Unilateral Exit State" }
                    }

                    button {
                        r#type: "button",
                        disabled: busy.read().is_some(),
                        class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl border border-orange-500/40 bg-orange-500/10 hover:bg-orange-500/15 text-xs font-semibold text-orange-700 dark:text-orange-300 cursor-pointer disabled:opacity-50",
                        onclick: move |_| show_recovery_modal.set(true),
                        ShieldIcon { class: "w-3.5 h-3.5".to_string() }
                        "Emergency Recovery & Exit"
                        if recoverable_sats > 0 {
                            span { class: "px-1.5 py-0.5 rounded-full bg-amber-500/20 text-amber-800 dark:text-amber-200 text-[10px] font-mono tabular-nums",
                                "{format_sats_exact(recoverable_sats)}"
                            }
                        }
                    }

                    button {
                        r#type: "button",
                        disabled: busy.read().is_some(),
                        class: "px-3.5 py-2 rounded-xl bg-destructive/10 text-destructive hover:bg-destructive/20 text-xs font-semibold cursor-pointer disabled:opacity-50",
                        onclick: move |_| {
                            busy.set(Some("disconnect"));
                            spawn(async move {
                                spark::disconnect_wallet().await;
                                busy.set(None);
                            });
                        },
                        "Disconnect Wallet"
                    }
                }

                p { class: "text-[11px] text-muted-foreground leading-relaxed",
                    "Spark leaves and full unilateral exit pedigrees are durably encrypted on this device in your local TreeStore and survive restarts. Export a manual JSON snapshot after syncing if you want an off-device emergency backup."
                }

                if let Some(ref exp) = *exit_state_export.read() {
                    div { class: "rounded-xl border border-border bg-muted/25 p-3 space-y-2",
                        div { class: "flex flex-wrap items-center justify-between gap-2",
                            div { class: "space-y-0.5",
                                span { class: "text-xs font-semibold text-foreground block",
                                    "Unilateral Exit State Snapshot"
                                }
                                span { class: "text-[11px] text-muted-foreground font-mono tabular-nums",
                                    "{exp.total_leaves} leaf(s) · {exp.complete_chains} complete chain(s) · {format_sats_exact(exp.total_value_sats)}"
                                }
                            }
                            div { class: "flex items-center gap-1.5",
                                CopyButton {
                                    value: exp.exit_state.clone(),
                                    label: Some("Copy JSON".to_string()),
                                    icon: true,
                                }
                                button {
                                    r#type: "button",
                                    class: "text-xs text-muted-foreground hover:text-foreground underline cursor-pointer",
                                    onclick: move |_| {
                                        if let Ok(mut opt) = exit_state_export.try_write() {
                                            if let Some(ref mut e) = *opt {
                                                e.exit_state.zeroize();
                                            }
                                            *opt = None;
                                        }
                                    },
                                    "Hide"
                                }
                            }
                        }
                        if exp.incomplete_chains > 0 || (exp.total_leaves == 0 && balance_sats > 0) {
                            div { class: "rounded-lg border border-amber-500/40 bg-amber-500/10 p-2.5 text-[11px] text-amber-800 dark:text-amber-300 leading-relaxed",
                                if exp.incomplete_chains > 0 {
                                    "Pedigree completeness warning: {exp.incomplete_chains} of {exp.total_leaves} leaf chain(s) do not reach a root node yet. Sync your wallet so your encrypted TreeStore finishes resolving every ancestor chain, then re-export."
                                } else {
                                    "Pedigree completeness warning: 0 leaves were exported while your Spark balance is non-zero. Run Sync Wallet and re-export once synced."
                                }
                            }
                        }
                        pre { class: "max-h-40 overflow-auto scrollbar-styled text-[11px] font-mono text-muted-foreground whitespace-pre-wrap break-all",
                            "{exp.exit_state}"
                        }
                    }
                }

                // Device-local Breez API key override
                div { class: "pt-3 border-t border-border/70 space-y-2",
                    div { class: "flex flex-wrap items-center justify-between gap-2",
                        span { class: "text-xs font-medium text-foreground",
                            "Device-Local Breez API Key Override"
                        }
                        if has_api_override || spark::has_api_key_override() {
                            span { class: "text-[10px] font-medium px-2 py-0.5 rounded-full bg-orange-500/12 text-orange-700 dark:text-orange-300",
                                "Local Override Active"
                            }
                        }
                    }
                    p { class: "text-[11px] text-muted-foreground",
                        "Optional personal API key stored strictly in this device's secure storage (never synced to Nostr relays)."
                    }
                    div { class: "flex flex-wrap gap-2",
                        input {
                            r#type: "password",
                            autocomplete: "off",
                            class: "flex-1 min-w-[180px] px-3 py-1.5 rounded-xl border border-border bg-background text-xs font-mono text-foreground",
                            placeholder: "Paste Breez API key…",
                            value: "{api_key_input.read().as_str()}",
                            oninput: move |evt| api_key_input.set(Zeroizing::new(evt.value())),
                        }
                        button {
                            r#type: "button",
                            disabled: busy.read().is_some() || api_key_input.read().trim().is_empty(),
                            class: "px-3.5 py-1.5 rounded-xl bg-orange-600 hover:bg-orange-700 text-white text-xs font-semibold cursor-pointer disabled:opacity-50",
                            onclick: move |_| {
                                let key = Zeroizing::new(api_key_input.peek().as_str().to_string());
                                busy.set(Some("set_api"));
                                feedback.set(None);
                                spawn(async move {
                                    match spark::set_api_key_override(key.as_str()).await {
                                        Ok(()) => {
                                            if let Ok(mut buf) = api_key_input.try_write() {
                                                buf.zeroize();
                                            }
                                            feedback.set(Some(Ok("Saved local API key override and reconnected.".to_string())));
                                        }
                                        Err(e) => feedback.set(Some(Err(e))),
                                    }
                                    busy.set(None);
                                });
                            },
                            "Save"
                        }
                        if has_api_override {
                            button {
                                r#type: "button",
                                disabled: busy.read().is_some(),
                                class: "px-3 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground cursor-pointer disabled:opacity-50",
                                onclick: move |_| {
                                    busy.set(Some("clear_api"));
                                    feedback.set(None);
                                    spawn(async move {
                                        match spark::clear_api_key_override().await {
                                            Ok(()) => feedback.set(Some(Ok("Cleared local API key override.".to_string()))),
                                            Err(e) => feedback.set(Some(Err(e))),
                                        }
                                        busy.set(None);
                                    });
                                },
                                "Clear"
                            }
                        }
                    }
                }
            }

            if *show_recovery_modal.read() {
                SparkEmergencyRecoveryModal {
                    balance_sats,
                    recoverable_sats,
                    on_close: move |_| show_recovery_modal.set(false),
                }
            }

            if *show_remove_standalone_modal.read() {
                RemoveStandaloneSparkKeyModal {
                    on_removed: move |msg: String| {
                        show_remove_standalone_modal.set(false);
                        feedback.set(Some(Ok(msg)));
                    },
                    on_close: move |_| show_remove_standalone_modal.set(false),
                }
            }
        }
    }
}

/// Gate final confirmation of standalone Spark key removal (`W1-P1-07`):
/// requires step 2, a completed live asset inspection, explicit phrase backup
/// acknowledgement, and (when any assets remain) an explicit asset-override acknowledgement.
fn can_confirm_standalone_key_removal(
    step: u8,
    holdings: Option<&spark::init::SparkAssetHoldingsSummary>,
    backup_acked: bool,
    assets_override_acked: bool,
    busy: bool,
) -> bool {
    if step != 2 || busy || !backup_acked {
        return false;
    }
    let Some(h) = holdings else {
        return false;
    };
    !h.has_any_assets() || assets_override_acked
}

#[component]
fn RemoveStandaloneSparkKeyModal(
    on_removed: EventHandler<String>,
    on_close: EventHandler<()>,
) -> Element {
    let mut step = use_signal(|| 1u8);
    let mut scanning = use_signal(|| true);
    let mut removing = use_signal(|| false);
    let mut holdings = use_signal(|| {
        Option::<Result<spark::init::SparkAssetHoldingsSummary, String>>::None
    });
    let mut backup_acked = use_signal(|| false);
    let mut assets_override_acked = use_signal(|| false);
    let mut modal_error = use_signal(|| Option::<String>::None);
    let mut scan_started = use_signal(|| false);

    use_effect(move || {
        if *scan_started.peek() {
            return;
        }
        scan_started.set(true);
        scanning.set(true);
        holdings.set(None);
        spawn(async move {
            let res = spark::init::inspect_standalone_assets().await;
            holdings.set(Some(res));
            scanning.set(false);
        });
    });

    let holdings_snapshot = holdings.read().clone();
    let ok_holdings = holdings_snapshot
        .as_ref()
        .and_then(|res| res.as_ref().ok());
    let cur_step = *step.read();
    let is_busy = *scanning.read() || *removing.read();
    let can_confirm = can_confirm_standalone_key_removal(
        cur_step,
        ok_holdings,
        *backup_acked.read(),
        *assets_override_acked.read(),
        is_busy,
    );

    rsx! {
        Modal {
            open: true,
            title: Some("Remove Standalone Spark Key".to_string()),
            size: ModalSize::Md,
            dismissible: !*removing.read(),
            on_close: move |_| {
                if !*removing.peek() {
                    on_close.call(());
                }
            },
            ModalBody {
                div { class: "space-y-4 text-xs",
                    if let Some(ref err) = *modal_error.read() {
                        div { class: "rounded-xl border border-destructive/40 bg-destructive/10 p-3 text-destructive break-words",
                            "{err}"
                        }
                    }

                    if cur_step == 1 {
                        div { class: "space-y-3",
                            div { class: "rounded-xl border border-amber-500/40 bg-amber-500/10 p-3 flex items-start gap-2.5 text-amber-800 dark:text-amber-200",
                                AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                                div { class: "space-y-1",
                                    p { class: "font-semibold",
                                        "Step 1 of 2 — Inspect Standalone Wallet Assets"
                                    }
                                    p { class: "leading-relaxed",
                                        "Before removing your standalone Spark key, we check its live BTC balance, Spark tokens, unclaimed Bitcoin L1 deposits, and recoverable funds. Removing it will archive a local recovery copy under Archived Previous Spark Keys and revert Spark to your Unified Funding Key."
                                    }
                                }
                            }

                            if *scanning.read() {
                                div { class: "rounded-xl border border-border bg-muted/25 p-5 text-center space-y-2 text-muted-foreground",
                                    div { class: "w-5 h-5 mx-auto rounded-full border-2 border-orange-500 border-t-transparent animate-spin" }
                                    p { "Checking standalone Spark balance, tokens, deposits & recoverable funds…" }
                                }
                            } else if let Some(ref res) = holdings_snapshot {
                                match res {
                                    Ok(h) => rsx! {
                                        div { class: "rounded-xl border border-border bg-muted/25 p-3.5 space-y-2",
                                            div { class: "flex items-center justify-between gap-2",
                                                span { class: "text-muted-foreground", "Spendable Spark BTC Balance" }
                                                span { class: "font-mono font-semibold text-foreground tabular-nums",
                                                    "{format_sats_exact(h.balance_sats)}"
                                                }
                                            }
                                            div { class: "flex items-center justify-between gap-2",
                                                span { class: "text-muted-foreground", "Spark Token Holdings" }
                                                span { class: "font-mono font-semibold text-foreground tabular-nums",
                                                    "{h.token_count}"
                                                }
                                            }
                                            div { class: "flex items-center justify-between gap-2",
                                                span { class: "text-muted-foreground", "Unclaimed Bitcoin L1 Deposits" }
                                                span { class: "font-mono font-semibold text-foreground tabular-nums",
                                                    "{h.unclaimed_deposit_count}"
                                                }
                                            }
                                            div { class: "flex items-center justify-between gap-2",
                                                span { class: "text-muted-foreground", "Recoverable Funds (Emergency Exit)" }
                                                span { class: "font-mono font-semibold text-foreground tabular-nums",
                                                    "{format_sats_exact(h.recoverable_funds_sats)}"
                                                }
                                            }
                                        }

                                        if let Some(asset_summary) = h.describe_blocking_assets(true) {
                                            div { class: "rounded-xl border border-destructive/45 bg-destructive/10 p-3 space-y-1.5 text-destructive",
                                                p { class: "font-semibold",
                                                    "Assets Still Present on This Standalone Key"
                                                }
                                                p { class: "leading-relaxed",
                                                    "Detected {asset_summary}. Strongly recommended: cancel and sweep/transfer these funds or claim/recover deposits before removing this key."
                                                }
                                            }
                                        } else {
                                            div { class: "rounded-xl border border-emerald-500/35 bg-emerald-500/10 p-3 text-emerald-700 dark:text-emerald-300",
                                                "No spendable sats, Spark tokens, unclaimed deposits, or recoverable funds detected on this standalone key."
                                            }
                                        }
                                    },
                                    Err(err) => rsx! {
                                        div { class: "rounded-xl border border-destructive/40 bg-destructive/10 p-3.5 space-y-2.5 text-destructive",
                                            p { class: "font-semibold",
                                                "Could not verify standalone Spark wallet assets"
                                            }
                                            p { class: "break-words", "{err}" }
                                            button {
                                                r#type: "button",
                                                disabled: *scanning.read(),
                                                class: "px-3 py-1.5 rounded-lg bg-destructive text-destructive-foreground font-semibold cursor-pointer disabled:opacity-50",
                                                onclick: move |_| {
                                                    scanning.set(true);
                                                    holdings.set(None);
                                                    modal_error.set(None);
                                                    spawn(async move {
                                                        let res = spark::init::inspect_standalone_assets().await;
                                                        holdings.set(Some(res));
                                                        scanning.set(false);
                                                    });
                                                },
                                                "Retry Asset Scan"
                                            }
                                        }
                                    },
                                }
                            }

                            div { class: "flex items-center justify-end gap-2 pt-2 border-t border-border/70",
                                button {
                                    r#type: "button",
                                    disabled: *removing.read(),
                                    class: "px-3.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-foreground font-medium cursor-pointer disabled:opacity-50",
                                    onclick: move |_| on_close.call(()),
                                    "Cancel"
                                }
                                button {
                                    r#type: "button",
                                    disabled: *scanning.read() || ok_holdings.is_none(),
                                    class: "px-4 py-2 rounded-xl bg-destructive text-destructive-foreground hover:bg-destructive/90 font-semibold cursor-pointer disabled:opacity-50",
                                    onclick: move |_| {
                                        backup_acked.set(false);
                                        assets_override_acked.set(false);
                                        modal_error.set(None);
                                        step.set(2);
                                    },
                                    "Continue to Final Confirmation →"
                                }
                            }
                        }
                    } else {
                        div { class: "space-y-3",
                            div { class: "rounded-xl border border-destructive/45 bg-destructive/10 p-3 flex items-start gap-2.5 text-destructive",
                                AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                                div { class: "space-y-1",
                                    p { class: "font-semibold",
                                        "Step 2 of 2 — Confirm Archive & Removal"
                                    }
                                    p { class: "leading-relaxed",
                                        "Your standalone phrase will be archived safely under Archived Previous Spark Keys before the active standalone slot is cleared and synced to your encrypted preferences."
                                    }
                                }
                            }

                            label { class: "flex items-start gap-2.5 p-3 rounded-xl border border-border bg-muted/20 cursor-pointer",
                                input {
                                    r#type: "checkbox",
                                    class: "mt-0.5 rounded border-border",
                                    checked: *backup_acked.read(),
                                    disabled: *removing.read(),
                                    onchange: move |evt| backup_acked.set(evt.checked()),
                                }
                                span { class: "text-foreground leading-relaxed",
                                    "I have backed up my standalone Spark recovery phrase offline and understand it will be archived locally and removed as my active standalone Spark key."
                                }
                            }

                            if let Some(asset_summary) = ok_holdings.and_then(|h| h.describe_blocking_assets(true)) {
                                label { class: "flex items-start gap-2.5 p-3 rounded-xl border border-destructive/40 bg-destructive/8 cursor-pointer",
                                    input {
                                        r#type: "checkbox",
                                        class: "mt-0.5 rounded border-border",
                                        checked: *assets_override_acked.read(),
                                        disabled: *removing.read(),
                                        onchange: move |evt| assets_override_acked.set(evt.checked()),
                                    }
                                    span { class: "text-destructive leading-relaxed",
                                        "I acknowledge this standalone key still holds {asset_summary} and want to archive and remove it anyway."
                                    }
                                }
                            }

                            div { class: "flex items-center justify-end gap-2 pt-2 border-t border-border/70",
                                button {
                                    r#type: "button",
                                    disabled: *removing.read(),
                                    class: "px-3.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-foreground font-medium cursor-pointer disabled:opacity-50",
                                    onclick: move |_| {
                                        modal_error.set(None);
                                        step.set(1);
                                    },
                                    "Back"
                                }
                                button {
                                    r#type: "button",
                                    disabled: !can_confirm,
                                    class: "px-4 py-2 rounded-xl bg-destructive text-destructive-foreground hover:bg-destructive/90 font-semibold cursor-pointer disabled:opacity-50",
                                    onclick: move |_| {
                                        removing.set(true);
                                        modal_error.set(None);
                                        spawn(async move {
                                            match spark::clear_standalone_mnemonic().await {
                                                Ok(()) => {
                                                    removing.set(false);
                                                    on_removed.call(
                                                        "Archived standalone Spark key to Archived Previous Spark Keys and switched to Unified Funding Key.".to_string()
                                                    );
                                                }
                                                Err(e) => {
                                                    modal_error.set(Some(e));
                                                    removing.set(false);
                                                }
                                            }
                                        });
                                    },
                                    if *removing.read() { "Archiving & Removing…" } else { "Archive & Remove Standalone Key" }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod remove_standalone_modal_tests {
    use super::*;
    use crate::stores::spark::init::SparkAssetHoldingsSummary;

    #[test]
    fn destructive_removal_gate_requires_step2_scan_backup_ack_and_asset_ack() {
        let empty = SparkAssetHoldingsSummary::default();
        let funded = SparkAssetHoldingsSummary {
            balance_sats: 1_000,
            token_count: 1,
            unclaimed_deposit_count: 1,
            recoverable_funds_sats: 500,
        };

        // Step 1 or missing scan result always blocked.
        assert!(!can_confirm_standalone_key_removal(1, Some(&empty), true, true, false));
        assert!(!can_confirm_standalone_key_removal(2, None, true, true, false));
        // Step 2 without phrase backup ack blocked even when empty.
        assert!(!can_confirm_standalone_key_removal(2, Some(&empty), false, true, false));
        // Step 2 while busy blocked.
        assert!(!can_confirm_standalone_key_removal(2, Some(&empty), true, false, true));
        // Step 2 with empty holdings + backup ack allowed.
        assert!(can_confirm_standalone_key_removal(2, Some(&empty), true, false, false));
        // Step 2 with remaining assets requires BOTH backup ack and asset override ack.
        assert!(!can_confirm_standalone_key_removal(2, Some(&funded), true, false, false));
        assert!(!can_confirm_standalone_key_removal(2, Some(&funded), false, true, false));
        assert!(can_confirm_standalone_key_removal(2, Some(&funded), true, true, false));
    }
}

fn tx_kind_label(kind: SparkRecoveryTxKind) -> &'static str {
    match kind {
        SparkRecoveryTxKind::Cooperative => "Cooperative",
        SparkRecoveryTxKind::FanOut => "CPFP Fan-Out",
        SparkRecoveryTxKind::Node => "Tree Node",
        SparkRecoveryTxKind::Refund => "Refund",
        SparkRecoveryTxKind::Sweep => "Final Sweep",
    }
}

fn tx_status_badge(status: &SparkExitTxStatus) -> (&'static str, String) {
    match status {
        SparkExitTxStatus::Confirmed {
            block_height: Some(h),
        } => (
            "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300",
            format!("Confirmed (block {h})"),
        ),
        SparkExitTxStatus::Confirmed { block_height: None } => (
            "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300",
            "Confirmed".to_string(),
        ),
        SparkExitTxStatus::Ready => (
            "bg-orange-500/15 text-orange-700 dark:text-orange-300",
            "Ready to Broadcast".to_string(),
        ),
        SparkExitTxStatus::WaitingForDependencies => (
            "bg-amber-500/15 text-amber-800 dark:text-amber-300",
            "Waiting for Dependencies".to_string(),
        ),
        SparkExitTxStatus::WaitingForTimelock {
            spendable_at_height: Some(h),
        } => (
            "bg-amber-500/15 text-amber-800 dark:text-amber-300",
            format!("Waiting for Timelock (block {h})"),
        ),
        SparkExitTxStatus::WaitingForTimelock {
            spendable_at_height: None,
        } => (
            "bg-amber-500/15 text-amber-800 dark:text-amber-300",
            "Waiting for Timelock".to_string(),
        ),
        SparkExitTxStatus::Unverified => (
            "bg-muted text-muted-foreground",
            "Unverified On-Chain".to_string(),
        ),
    }
}

#[component]
fn SparkEmergencyRecoveryModal(
    balance_sats: u64,
    recoverable_sats: u64,
    on_close: EventHandler<()>,
) -> Element {
    let mut modal_busy = use_signal(|| Option::<&'static str>::None);
    let mut modal_feedback = use_signal(|| Option::<Result<String, String>>::None);

    // Export / Import state
    let mut export_snapshot = use_signal(|| Option::<SparkExitStateExport>::None);
    let mut import_json_input = use_signal(|| Zeroizing::new(String::new()));
    let mut import_result = use_signal(|| Option::<SparkExitStateImportResult>::None);

    // Recovery quote / build / check state
    let mut dest_btc_input = use_signal(String::new);
    let mut fee_rate_input = use_signal(|| "5".to_string());
    let mut select_all_leaves = use_signal(|| false);
    let mut prepared_quote = use_signal(|| Option::<SparkPrepareRecoverFundsResult>::None);
    let mut built_recovery = use_signal(|| Option::<SparkRecoverFundsResult>::None);
    let mut check_verdict = use_signal(|| Option::<SparkRecoveryVerdict>::None);
    let mut saved_recovery_input = use_signal(|| Zeroizing::new(String::new()));

    // Zeroize sensitive exit/recovery buffers on modal unmount.
    use_drop(move || {
        if let Ok(mut buf) = import_json_input.try_write() {
            buf.zeroize();
        }
        if let Ok(mut buf) = saved_recovery_input.try_write() {
            buf.zeroize();
        }
        if let Ok(mut opt) = export_snapshot.try_write() {
            if let Some(ref mut exp) = *opt {
                exp.exit_state.zeroize();
            }
            *opt = None;
        }
        if let Ok(mut opt) = prepared_quote.try_write() {
            if let Some(ref mut q) = *opt {
                q.prepared_json.zeroize();
            }
            *opt = None;
        }
        if let Ok(mut opt) = built_recovery.try_write() {
            if let Some(ref mut r) = *opt {
                r.recovery_json.zeroize();
            }
            *opt = None;
        }
    });

    let parsed_fee_rate = fee_rate_input
        .read()
        .trim()
        .parse::<u64>()
        .ok()
        .filter(|&r| r > 0);

    rsx! {
        Modal {
            open: true,
            title: Some("Emergency Recovery & Unilateral Exit".to_string()),
            size: ModalSize::Xl,
            anchor: ModalAnchor::Top,
            dismissible: modal_busy.read().is_none(),
            on_close: move |_| {
                if let Ok(mut buf) = import_json_input.try_write() {
                    buf.zeroize();
                }
                if let Ok(mut buf) = saved_recovery_input.try_write() {
                    buf.zeroize();
                }
                if let Ok(mut opt) = export_snapshot.try_write() {
                    if let Some(ref mut exp) = *opt {
                        exp.exit_state.zeroize();
                    }
                    *opt = None;
                }
                if let Ok(mut opt) = prepared_quote.try_write() {
                    if let Some(ref mut q) = *opt {
                        q.prepared_json.zeroize();
                    }
                    *opt = None;
                }
                if let Ok(mut opt) = built_recovery.try_write() {
                    if let Some(ref mut r) = *opt {
                        r.recovery_json.zeroize();
                    }
                    *opt = None;
                }
                on_close.call(());
            },
            ModalBody {
                div { class: "max-h-[75vh] overflow-y-auto scrollbar-styled space-y-5 pr-1",
                    if let Some(ref fb) = *modal_feedback.read() {
                        match fb {
                            Ok(ok) => rsx! {
                                div { class: "rounded-xl border border-emerald-500/30 bg-emerald-500/10 p-3 text-xs text-emerald-700 dark:text-emerald-300 break-words",
                                    "{ok}"
                                }
                            },
                            Err(err) => rsx! {
                                div { class: "rounded-xl border border-destructive/40 bg-destructive/10 p-3 text-xs text-destructive break-words",
                                    "{err}"
                                }
                            },
                        }
                    }

                    // ── A. Unilateral Exit Pedigree Backup & Restore ──
                    div { class: "rounded-xl border border-border bg-muted/20 p-3.5 space-y-3",
                        div { class: "flex flex-wrap items-center justify-between gap-2",
                            h3 { class: "text-xs font-semibold text-foreground",
                                "1. Unilateral Exit State Backup & Import"
                            }
                            if recoverable_sats > 0 {
                                span { class: "px-2 py-0.5 rounded-full bg-amber-500/15 text-amber-800 dark:text-amber-300 text-[11px] font-mono tabular-nums",
                                    "Recoverable: {format_sats_exact(recoverable_sats)}"
                                }
                            }
                        }
                        p { class: "text-[11px] text-muted-foreground leading-relaxed",
                            "Your wallet durably encrypts all Spark leaves and unilateral exit pedigrees on this device in its local TreeStore across restarts. Export a manual JSON snapshot after syncing if you want an off-device cold backup."
                        }
                        div { class: "flex flex-wrap gap-2",
                            button {
                                r#type: "button",
                                disabled: modal_busy.read().is_some(),
                                class: "px-3 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground cursor-pointer disabled:opacity-50",
                                onclick: move |_| {
                                    modal_busy.set(Some("export"));
                                    modal_feedback.set(None);
                                    spawn(async move {
                                        match spark::export_unilateral_exit_state().await {
                                            Ok(exp) => export_snapshot.set(Some(exp)),
                                            Err(e) => modal_feedback.set(Some(Err(e))),
                                        }
                                        modal_busy.set(None);
                                    });
                                },
                                if *modal_busy.read() == Some("export") { "Exporting…" } else { "Export Exit State" }
                            }
                        }

                        if let Some(ref exp) = *export_snapshot.read() {
                            div { class: "rounded-xl border border-border bg-background p-3 space-y-2",
                                div { class: "flex flex-wrap items-center justify-between gap-2",
                                    span { class: "text-[11px] font-mono text-foreground tabular-nums",
                                        "{exp.total_leaves} leaf(s) · {exp.complete_chains} complete · {exp.incomplete_chains} incomplete · {format_sats_exact(exp.total_value_sats)}"
                                    }
                                    CopyButton {
                                        value: exp.exit_state.clone(),
                                        label: Some("Copy JSON".to_string()),
                                        icon: true,
                                    }
                                }
                                if exp.incomplete_chains > 0 || (exp.total_leaves == 0 && balance_sats > 0) {
                                    p { class: "rounded-lg border border-amber-500/40 bg-amber-500/10 p-2 text-[11px] text-amber-800 dark:text-amber-300",
                                        "Pedigree completeness warning: sync with Spark operators so your encrypted TreeStore finishes resolving every leaf's ancestor chain back to its root, then re-export."
                                    }
                                }
                                pre { class: "max-h-32 overflow-auto scrollbar-styled text-[10px] font-mono text-muted-foreground whitespace-pre-wrap break-all",
                                    "{exp.exit_state}"
                                }
                            }
                        }

                        div { class: "pt-2 border-t border-border/60 space-y-2",
                            label { class: "text-[11px] font-medium text-foreground block",
                                "Import Unilateral Exit State JSON"
                            }
                            textarea {
                                class: "w-full h-20 p-2 rounded-xl border border-border bg-background text-[11px] font-mono text-foreground resize-none",
                                placeholder: "Paste previously exported unilateral exit state JSON…",
                                value: "{import_json_input.read().as_str()}",
                                oninput: move |evt| import_json_input.set(Zeroizing::new(evt.value())),
                            }
                            div { class: "flex flex-wrap items-center gap-2",
                                button {
                                    r#type: "button",
                                    disabled: modal_busy.read().is_some() || import_json_input.read().trim().is_empty(),
                                    class: "px-3 py-1.5 rounded-xl bg-orange-600 hover:bg-orange-700 text-white text-xs font-semibold cursor-pointer disabled:opacity-50",
                                    onclick: move |_| {
                                        let payload = Zeroizing::new(import_json_input.peek().as_str().to_string());
                                        modal_busy.set(Some("import"));
                                        modal_feedback.set(None);
                                        spawn(async move {
                                            match spark::import_unilateral_exit_state(payload.as_str()).await {
                                                Ok(res) => {
                                                    if let Ok(mut buf) = import_json_input.try_write() {
                                                        buf.zeroize();
                                                    }
                                                    import_result.set(Some(res));
                                                    modal_feedback.set(Some(Ok(
                                                        "Imported unilateral exit state and persisted encrypted locally. Note: an older snapshot may temporarily show spent leaves until the next sync reconciles with operators.".to_string()
                                                    )));
                                                }
                                                Err(e) => modal_feedback.set(Some(Err(e))),
                                            }
                                            modal_busy.set(None);
                                        });
                                    },
                                    if *modal_busy.read() == Some("import") { "Importing…" } else { "Import Exit State" }
                                }
                            }
                            if let Some(ref res) = *import_result.read() {
                                p { class: "text-[11px] font-mono text-muted-foreground tabular-nums",
                                    "Imported: {res.imported_leaves} · Skipped foreign: {res.skipped_foreign_leaves} · Skipped conflicting: {res.skipped_conflicting_leaves} · Skipped chains: {res.skipped_chains}"
                                }
                            }
                        }
                    }

                    // ── B. Prepare & Build Recovery Transactions ──
                    div { class: "rounded-xl border border-border bg-muted/20 p-3.5 space-y-3",
                        h3 { class: "text-xs font-semibold text-foreground",
                            "2. Prepare & Build On-Chain Fund Recovery"
                        }
                        p { class: "text-[11px] text-muted-foreground leading-relaxed",
                            "Builds signed Bitcoin transactions for cooperative watchtower recoveries and unilateral leaves that do not require external CPFP funding. Transactions are NOT automatically broadcast — review and broadcast them in the exact order shown below."
                        }

                        div { class: "grid grid-cols-1 sm:grid-cols-3 gap-2",
                            div { class: "sm:col-span-2 space-y-1",
                                label { class: "text-[11px] font-medium text-foreground block",
                                    "Destination Bitcoin L1 Address"
                                }
                                input {
                                    r#type: "text",
                                    class: "w-full px-3 py-1.5 rounded-xl border border-border bg-background text-xs font-mono text-foreground",
                                    placeholder: "bc1q… or bc1p…",
                                    value: "{dest_btc_input.read()}",
                                    oninput: move |evt| {
                                        dest_btc_input.set(evt.value());
                                        prepared_quote.set(None);
                                    },
                                }
                            }
                            div { class: "space-y-1",
                                label { class: "text-[11px] font-medium text-foreground block",
                                    "Fee Rate (sat/vB)"
                                }
                                input {
                                    r#type: "number",
                                    min: "1",
                                    class: "w-full px-3 py-1.5 rounded-xl border border-border bg-background text-xs font-mono text-foreground",
                                    value: "{fee_rate_input.read()}",
                                    oninput: move |evt| {
                                        fee_rate_input.set(evt.value());
                                        prepared_quote.set(None);
                                    },
                                }
                            }
                        }

                        div { class: "flex flex-wrap items-center gap-2",
                            button {
                                r#type: "button",
                                class: if !*select_all_leaves.read() {
                                    "px-2.5 py-1 rounded-lg bg-orange-600 text-white text-[11px] font-semibold cursor-pointer"
                                } else {
                                    "px-2.5 py-1 rounded-lg border border-border bg-background text-[11px] text-muted-foreground hover:text-foreground cursor-pointer"
                                },
                                onclick: move |_| {
                                    select_all_leaves.set(false);
                                    prepared_quote.set(None);
                                },
                                "Recoverable Leaves Only"
                            }
                            button {
                                r#type: "button",
                                class: if *select_all_leaves.read() {
                                    "px-2.5 py-1 rounded-lg bg-orange-600 text-white text-[11px] font-semibold cursor-pointer"
                                } else {
                                    "px-2.5 py-1 rounded-lg border border-border bg-background text-[11px] text-muted-foreground hover:text-foreground cursor-pointer"
                                },
                                onclick: move |_| {
                                    select_all_leaves.set(true);
                                    prepared_quote.set(None);
                                },
                                "All Leaves (Emergency Exit)"
                            }
                        }

                        button {
                            r#type: "button",
                            disabled: modal_busy.read().is_some()
                                || dest_btc_input.read().trim().is_empty()
                                || parsed_fee_rate.is_none(),
                            class: "px-3.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-semibold text-foreground cursor-pointer disabled:opacity-50",
                            onclick: move |_| {
                                let dest = dest_btc_input.peek().trim().to_string();
                                let Some(rate) = parsed_fee_rate else {
                                    return;
                                };
                                let sel = if *select_all_leaves.peek() {
                                    SparkRecoverySelection::All
                                } else {
                                    SparkRecoverySelection::RecoverableOnly
                                };
                                modal_busy.set(Some("prepare_recover"));
                                modal_feedback.set(None);
                                spawn(async move {
                                    match spark::prepare_recover_funds(&dest, rate, sel).await {
                                        Ok(q) => prepared_quote.set(Some(q)),
                                        Err(e) => modal_feedback.set(Some(Err(e))),
                                    }
                                    modal_busy.set(None);
                                });
                            },
                            if *modal_busy.read() == Some("prepare_recover") { "Preparing Recovery Quote…" } else { "Prepare Recovery Quote" }
                        }

                        if let Some(ref q) = *prepared_quote.read() {
                            {
                                let coop_count = q
                                    .leaves
                                    .iter()
                                    .filter(|l| l.method == SparkRecoveryMethod::Cooperative)
                                    .count();
                                let unilat_count = q
                                    .leaves
                                    .iter()
                                    .filter(|l| l.method == SparkRecoveryMethod::Unilateral)
                                    .count();
                                let needs_ext = q.requires_external_funding;
                                rsx! {
                                    div { class: "rounded-xl border border-border bg-background p-3 space-y-2.5 text-xs",
                                        div { class: "grid grid-cols-2 gap-1.5 text-[11px]",
                                            span { class: "text-muted-foreground", "Selected Leaves" }
                                            span { class: "font-mono text-right text-foreground tabular-nums",
                                                "{q.leaves.len()} ({coop_count} cooperative, {unilat_count} unilateral)"
                                            }
                                            span { class: "text-muted-foreground", "Recoverable Value" }
                                            span { class: "font-mono text-right font-semibold text-foreground tabular-nums",
                                                "{format_sats_exact(q.recoverable_value_sats)}"
                                            }
                                            span { class: "text-muted-foreground", "Total Estimated Fees" }
                                            span { class: "font-mono text-right text-foreground tabular-nums",
                                                "{format_sats_exact(q.total_fee_sats)} (@ {q.fee_rate_sat_per_vbyte} sat/vB)"
                                            }
                                        }
                                        if needs_ext {
                                            div { class: "rounded-lg border border-amber-500/40 bg-amber-500/10 p-2.5 text-[11px] text-amber-800 dark:text-amber-300 leading-relaxed",
                                                "Unilateral leaves in this quote require external Bitcoin L1 CPFP funding ("
                                                if let Some(sats) = q.funding_single_utxo_sats {
                                                    "{format_sats_exact(sats)} single UTXO across {q.funding_branches_count} branch(es)"
                                                } else {
                                                    "{q.funding_branches_count} branch(es)"
                                                }
                                                ") and an external CPFP signer."
                                                if coop_count > 0 {
                                                    " You can still build and sign the {coop_count} cooperative watchtower recovery leaf(s) below without external funding."
                                                }
                                            }
                                        }
                                        if !q.skipped.is_empty() {
                                            div { class: "space-y-1 pt-1 border-t border-border/60",
                                                p { class: "text-[11px] font-medium text-muted-foreground",
                                                    "Skipped Leaves ({q.skipped.len()})"
                                                }
                                                for sk in q.skipped.iter() {
                                                    p {
                                                        key: "{sk.leaf_id}",
                                                        class: "text-[10px] font-mono text-muted-foreground break-words",
                                                        "{sk.leaf_id} ({format_sats_exact(sk.value_sats)}): {sk.reason}"
                                                    }
                                                }
                                            }
                                        }
                                        if !q.leaves.is_empty() && (!needs_ext || coop_count > 0) {
                                            {
                                                let prepared_json_for_build = q.prepared_json.clone();
                                                rsx! {
                                                    button {
                                                        r#type: "button",
                                                        disabled: modal_busy.read().is_some(),
                                                        class: "px-3.5 py-2 rounded-xl bg-orange-600 hover:bg-orange-700 text-white text-xs font-semibold cursor-pointer disabled:opacity-50",
                                                        onclick: move |_| {
                                                            let pjson = prepared_json_for_build.clone();
                                                            let coop_only = needs_ext;
                                                            modal_busy.set(Some("recover"));
                                                            modal_feedback.set(None);
                                                            spawn(async move {
                                                                match spark::recover_funds(&pjson, coop_only).await {
                                                                    Ok(res) => {
                                                                        check_verdict.set(None);
                                                                        built_recovery.set(Some(res));
                                                                        modal_feedback.set(Some(Ok(
                                                                            "Built signed recovery transactions. Broadcast them in exact order below — Spark does not auto-broadcast.".to_string()
                                                                        )));
                                                                    }
                                                                    Err(e) => modal_feedback.set(Some(Err(e))),
                                                                }
                                                                modal_busy.set(None);
                                                            });
                                                        },
                                                        if *modal_busy.read() == Some("recover") {
                                                            "Building Signed Transactions…"
                                                        } else if needs_ext {
                                                            "Build Cooperative Recovery Transactions"
                                                        } else {
                                                            "Build Signed Recovery Transactions"
                                                        }
                                                    }
                                                }
                                            }
                                        } else if q.leaves.is_empty() {
                                            p { class: "text-[11px] text-muted-foreground",
                                                "No recoverable leaves matched this selection."
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // ── C. Built Recovery Transactions & On-Chain Status Verification ──
                    div { class: "rounded-xl border border-border bg-muted/20 p-3.5 space-y-3",
                        div { class: "flex flex-wrap items-center justify-between gap-2",
                            h3 { class: "text-xs font-semibold text-foreground",
                                "3. Signed Transactions & On-Chain Recovery Status"
                            }
                            if let Some(ref verdict) = *check_verdict.read() {
                                match verdict {
                                    SparkRecoveryVerdict::Done => rsx! {
                                        span { class: "px-2 py-0.5 rounded-full bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 text-[11px] font-semibold",
                                            "Verdict: Done (Confirmed)"
                                        }
                                    },
                                    SparkRecoveryVerdict::Valid => rsx! {
                                        span { class: "px-2 py-0.5 rounded-full bg-amber-500/15 text-amber-800 dark:text-amber-300 text-[11px] font-semibold",
                                            "Verdict: Valid (Broadcast Ready Txs)"
                                        }
                                    },
                                    SparkRecoveryVerdict::Redo { reason } => rsx! {
                                        span { class: "px-2 py-0.5 rounded-full bg-destructive/15 text-destructive text-[11px] font-semibold",
                                            "Verdict: Redo ({reason})"
                                        }
                                    },
                                }
                            }
                        }

                        if let Some(ref rec) = *built_recovery.read() {
                            div { class: "rounded-lg border border-amber-500/40 bg-amber-500/10 p-2.5 text-[11px] text-amber-800 dark:text-amber-300 leading-relaxed space-y-1",
                                p { class: "font-semibold", "Broadcast Instructions (Manual Broadcast Required)" }
                                p {
                                    "1. Broadcast transactions in order (#1, #2, …) using your Bitcoin node or a raw transaction push service."
                                }
                                p {
                                    "2. Only broadcast transactions marked Ready. If a transaction lists depends_on txids, wait for those transactions to confirm first."
                                }
                                p {
                                    "3. If csv_timelock_blocks is shown, wait that many confirmations after the parent confirms before broadcasting. If cpfp_tx_hex is present, submit tx_hex and cpfp_tx_hex together as a 1p1c package."
                                }
                            }

                            div { class: "flex flex-wrap items-center gap-2",
                                {
                                    let rec_json = rec.recovery_json.clone();
                                    rsx! {
                                        button {
                                            r#type: "button",
                                            disabled: modal_busy.read().is_some(),
                                            class: "px-3 py-1.5 rounded-xl bg-orange-600 hover:bg-orange-700 text-white text-xs font-semibold cursor-pointer disabled:opacity-50",
                                            onclick: move |_| {
                                                let rj = rec_json.clone();
                                                modal_busy.set(Some("check_recover"));
                                                modal_feedback.set(None);
                                                spawn(async move {
                                                    match spark::check_recover_funds(&rj).await {
                                                        Ok(checked) => {
                                                            check_verdict.set(Some(checked.verdict));
                                                            built_recovery.set(Some(checked.recovery));
                                                        }
                                                        Err(e) => modal_feedback.set(Some(Err(e))),
                                                    }
                                                    modal_busy.set(None);
                                                });
                                            },
                                            if *modal_busy.read() == Some("check_recover") { "Checking Chain…" } else { "Check On-Chain Status" }
                                        }
                                    }
                                }
                                CopyButton {
                                    value: rec.recovery_json.clone(),
                                    label: Some("Copy Recovery Bundle JSON".to_string()),
                                    icon: true,
                                }
                            }

                            if !rec.failed.is_empty() {
                                div { class: "rounded-lg border border-destructive/40 bg-destructive/10 p-2.5 space-y-1 text-[11px] text-destructive",
                                    p { class: "font-semibold", "Failed Cooperative Leaves ({rec.failed.len()})" }
                                    for f in rec.failed.iter() {
                                        p {
                                            key: "{f.leaf_id}",
                                            class: "font-mono text-[10px] break-all",
                                            "{f.leaf_id} ({f.output_txid}:{f.output_vout}): {f.error}"
                                        }
                                    }
                                }
                            }

                            div { class: "space-y-2.5",
                                for (idx, tx) in rec.transactions.iter().enumerate() {
                                    div {
                                        key: "{tx.txid}",
                                        class: "rounded-xl border border-border bg-background p-3 space-y-2 text-[11px]",
                                        {
                                            let (badge_cls, status_text) = tx_status_badge(&tx.status);
                                            let deps_str = tx.depends_on.join(", ");
                                            rsx! {
                                                div { class: "flex flex-wrap items-center justify-between gap-2",
                                                    span { class: "font-semibold text-foreground",
                                                        "#{idx + 1} · {tx_kind_label(tx.kind)}"
                                                    }
                                                    span { class: "px-2 py-0.5 rounded-full text-[10px] font-semibold {badge_cls}",
                                                        "{status_text}"
                                                    }
                                                }
                                                p { class: "font-mono text-[10px] text-muted-foreground break-all",
                                                    "txid: {tx.txid}"
                                                }
                                                if let Some(blocks) = tx.csv_timelock_blocks {
                                                    p { class: "text-[11px] font-medium text-amber-800 dark:text-amber-300",
                                                        "CSV Timelock: wait {blocks} block(s) after parent confirms"
                                                    }
                                                }
                                                if !deps_str.is_empty() {
                                                    p { class: "font-mono text-[10px] text-muted-foreground break-all",
                                                        "depends_on: {deps_str}"
                                                    }
                                                }
                                                div { class: "flex flex-wrap items-center gap-2",
                                                    CopyButton {
                                                        value: tx.tx_hex.clone(),
                                                        label: Some("Copy Raw Tx Hex".to_string()),
                                                        icon: true,
                                                    }
                                                    if let Some(ref cpfp_hex) = tx.cpfp_tx_hex {
                                                        CopyButton {
                                                            value: cpfp_hex.clone(),
                                                            label: Some("Copy CPFP Child Hex".to_string()),
                                                            icon: true,
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        // Paste a previously saved Recovery Bundle JSON to re-check on-chain status across restarts
                        div { class: "pt-2 border-t border-border/60 space-y-2",
                            label { class: "text-[11px] font-medium text-foreground block",
                                "Check a Saved Recovery Bundle JSON"
                            }
                            textarea {
                                class: "w-full h-16 p-2 rounded-xl border border-border bg-background text-[11px] font-mono text-foreground resize-none",
                                placeholder: "Paste saved Recovery Bundle JSON from a previous session…",
                                value: "{saved_recovery_input.read().as_str()}",
                                oninput: move |evt| saved_recovery_input.set(Zeroizing::new(evt.value())),
                            }
                            button {
                                r#type: "button",
                                disabled: modal_busy.read().is_some() || saved_recovery_input.read().trim().is_empty(),
                                class: "px-3 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground cursor-pointer disabled:opacity-50",
                                onclick: move |_| {
                                    let rj = Zeroizing::new(saved_recovery_input.peek().as_str().to_string());
                                    modal_busy.set(Some("check_saved"));
                                    modal_feedback.set(None);
                                    spawn(async move {
                                        match spark::check_recover_funds(rj.as_str()).await {
                                            Ok(checked) => {
                                                if let Ok(mut buf) = saved_recovery_input.try_write() {
                                                    buf.zeroize();
                                                }
                                                check_verdict.set(Some(checked.verdict));
                                                built_recovery.set(Some(checked.recovery));
                                            }
                                            Err(e) => modal_feedback.set(Some(Err(e))),
                                        }
                                        modal_busy.set(None);
                                    });
                                },
                                if *modal_busy.read() == Some("check_saved") { "Checking…" } else { "Load & Check Saved Bundle" }
                            }
                        }
                    }
                }
            }
        }
    }
}
