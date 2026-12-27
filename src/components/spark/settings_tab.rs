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
use zeroize::Zeroize;

use crate::components::copy_button::CopyButton;
use crate::components::icons::{BoltIcon, CheckCircleIcon, KeyIcon, RefreshIcon, ShieldIcon};
use crate::hooks::use_stale_guard;
use crate::stores::onboarding;
use crate::stores::spark::{
    self, SparkKeySource, SparkWalletStoreStoreExt, SPARK_WALLET,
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

    let has_unified = {
        let _tick = *onboarding::FUNDS_KEY_MODAL_OPEN.read();
        onboarding::funds_mnemonic_word_count().is_some()
    };

    let mut busy = use_signal(|| Option::<&'static str>::None);
    let mut feedback = use_signal(|| Option::<Result<String, String>>::None);

    // Key import / migration signals
    let mut import_words = use_signal(String::new);
    let mut transfer_ln_on_migrate = use_signal(|| true);

    // Lightning Address / domain signals
    let mut new_username = use_signal(String::new);
    let mut username_avail = use_signal(|| Option::<Result<bool, String>>::None);
    let mut domain_input = use_signal(|| prefs.custom_lnurl_domain.clone().unwrap_or_default());

    // Unilateral exit state + API key override
    let mut exit_state_json = use_signal(|| Option::<String>::None);
    let mut api_key_input = use_signal(String::new);

    let avail_guard = use_stale_guard();

    // Zeroize sensitive buffers on unmount.
    use_drop(move || {
        if let Ok(mut buf) = import_words.try_write() {
            buf.zeroize();
        }
        if let Ok(mut buf) = api_key_input.try_write() {
            buf.zeroize();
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
                                    busy.set(Some("clear_standalone"));
                                    feedback.set(None);
                                    spawn(async move {
                                        match spark::clear_standalone_mnemonic().await {
                                            Ok(()) => feedback.set(Some(Ok("Removed standalone Spark key.".to_string()))),
                                            Err(e) => feedback.set(Some(Err(e))),
                                        }
                                        busy.set(None);
                                    });
                                },
                                if *busy.read() == Some("clear_standalone") { "Removing…" } else { "Remove Standalone Key" }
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
                        value: "{import_words.read()}",
                        oninput: move |evt| import_words.set(evt.value()),
                    }
                    button {
                        r#type: "button",
                        disabled: busy.read().is_some() || import_words.read().trim().is_empty(),
                        class: "px-3.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-semibold text-foreground cursor-pointer disabled:opacity-50",
                        onclick: move |_| {
                            let phrase = import_words.peek().clone();
                            busy.set(Some("import_key"));
                            feedback.set(None);
                            spawn(async move {
                                match spark::import_standalone_mnemonic(&phrase).await {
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
                        if *busy.read() == Some("restore_backup") { "Restoring…" } else { "Restore from Backup" }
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
                                    Ok(json) => exit_state_json.set(Some(json)),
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

                if let Some(ref json) = *exit_state_json.read() {
                    div { class: "rounded-xl border border-border bg-muted/25 p-3 space-y-2",
                        div { class: "flex items-center justify-between gap-2",
                            span { class: "text-xs font-semibold text-foreground",
                                "Unilateral Exit State Snapshot"
                            }
                            div { class: "flex items-center gap-1.5",
                                CopyButton {
                                    value: json.clone(),
                                    label: Some("Copy JSON".to_string()),
                                    icon: true,
                                }
                                button {
                                    r#type: "button",
                                    class: "text-xs text-muted-foreground hover:text-foreground underline cursor-pointer",
                                    onclick: move |_| exit_state_json.set(None),
                                    "Hide"
                                }
                            }
                        }
                        pre { class: "max-h-40 overflow-auto scrollbar-styled text-[11px] font-mono text-muted-foreground whitespace-pre-wrap break-all",
                            "{json}"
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
                            value: "{api_key_input.read()}",
                            oninput: move |evt| api_key_input.set(evt.value()),
                        }
                        button {
                            r#type: "button",
                            disabled: busy.read().is_some() || api_key_input.read().trim().is_empty(),
                            class: "px-3.5 py-1.5 rounded-xl bg-orange-600 hover:bg-orange-700 text-white text-xs font-semibold cursor-pointer disabled:opacity-50",
                            onclick: move |_| {
                                let key = api_key_input.peek().clone();
                                busy.set(Some("set_api"));
                                feedback.set(None);
                                spawn(async move {
                                    match spark::set_api_key_override(&key).await {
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
        }
    }
}
