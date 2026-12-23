//! SIP-0002 Federated eCash Tab for `/scruplewallet`:
//! - Joined federations (balance, soft cap bar, retired-tree migration, CORS proxy, restore, remove)
//! - Send eCash modal (Bearer `scashA...` or P2PK SQIsign locked)
//! - Receive eCash modal (offline preview before swap-on-receipt)
//! - External L1 → eCash Deposit Quote modal
//! - Join Federation modal
//! - eCash Activity History

use dioxus::prelude::*;
use nostrblue_protocol::scruple_tips::{format_grains_exact, format_scruple_auto};
use nostrblue_scruple::ecash::state::EcashTxKind;
use nostrblue_scruple::ecash::token::{decode_token_offline, DecodedLock};
use nostrblue_scruple::{MintQuote, DEFAULT_FEDERATION_URL, PK_LEN};

use super::{parse_scruple_input_to_grains, truncate_mid};
use crate::components::copy_button::CopyButton;
use crate::components::icons::{
    AlertTriangleIcon, PlusIcon, RefreshIcon, SendIcon, ShieldIcon, TrashIcon,
};
use crate::components::modal::{Modal, ModalSize};
use crate::components::qr_code::QrCodeSvg;
use crate::stores::scruple::{self, ScrupleWalletStoreStoreExt, SCRUPLE_WALLET};

#[component]
pub fn ScrupleEcashTab() -> Element {
    let store = SCRUPLE_WALLET.resolve();
    let federations = store.federations().read().clone();
    let history = store.ecash_history().read().clone();

    // Modals
    let mut show_send_modal = use_signal(|| false);
    let mut show_receive_modal = use_signal(|| false);
    let mut show_join_modal = use_signal(|| false);
    let mut show_quote_modal = use_signal(|| false);

    // Send state
    let mut send_fed = use_signal(String::new);
    let mut send_amount = use_signal(String::new);
    let mut send_in_xsl = use_signal(|| true);
    let mut send_memo = use_signal(String::new);
    let mut send_p2pk_hex = use_signal(String::new);
    let mut send_locktime = use_signal(String::new);
    let mut send_busy = use_signal(|| false);
    let mut send_error = use_signal(|| None::<String>);
    let mut created_token = use_signal(|| None::<String>);

    // Receive state
    let mut recv_token = use_signal(String::new);
    let mut recv_busy = use_signal(|| false);
    let mut recv_error = use_signal(|| None::<String>);
    let mut recv_success = use_signal(|| None::<String>);

    // Join state
    let mut join_url = use_signal(|| DEFAULT_FEDERATION_URL.to_string());
    let mut join_proxy = use_signal(String::new);
    let mut join_busy = use_signal(|| false);
    let mut join_error = use_signal(|| None::<String>);

    // Deposit quote state
    let mut quote_fed = use_signal(String::new);
    let mut quote_amount = use_signal(String::new);
    let mut quote_in_xsl = use_signal(|| true);
    let mut quote_busy = use_signal(|| false);
    let mut quote_error = use_signal(|| None::<String>);
    let mut active_quote = use_signal(|| None::<MintQuote>);

    // Per-federation proxy editor state
    let mut editing_proxy_fed = use_signal(|| None::<String>);
    let mut proxy_input = use_signal(String::new);
    let mut action_feedback = use_signal(|| None::<String>);

    // Live offline preview for Receive modal
    let recv_preview = {
        let raw = recv_token.read().clone();
        if raw.trim().is_empty() {
            None
        } else {
            Some(decode_token_offline(&raw))
        }
    };

    rsx! {
        div { class: "space-y-5",
            // Quick action bar
            div { class: "flex flex-wrap items-center gap-2",
                button {
                    r#type: "button",
                    class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 transition cursor-pointer",
                    onclick: move |_| {
                        created_token.set(None);
                        send_error.set(None);
                        show_send_modal.set(true);
                    },
                    SendIcon { class: "w-3.5 h-3.5".to_string() }
                    "Send eCash"
                }
                button {
                    r#type: "button",
                    class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-xl border border-border bg-card hover:bg-accent text-foreground text-xs font-semibold transition cursor-pointer",
                    onclick: move |_| {
                        recv_error.set(None);
                        recv_success.set(None);
                        show_receive_modal.set(true);
                    },
                    "Receive Token"
                }
                button {
                    r#type: "button",
                    class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl border border-border bg-card hover:bg-accent text-foreground text-xs font-medium transition cursor-pointer",
                    onclick: move |_| {
                        active_quote.set(None);
                        quote_error.set(None);
                        show_quote_modal.set(true);
                    },
                    "External Deposit Quote"
                }
                button {
                    r#type: "button",
                    class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl border border-border bg-card hover:bg-accent text-foreground text-xs font-medium transition cursor-pointer ml-auto",
                    onclick: move |_| {
                        join_error.set(None);
                        show_join_modal.set(true);
                    },
                    PlusIcon { class: "w-3.5 h-3.5".to_string() }
                    "Join Federation"
                }
            }

            if let Some(ref fb) = *action_feedback.read() {
                div { class: "rounded-xl border border-emerald-500/30 bg-emerald-500/10 px-3.5 py-2.5 text-xs text-emerald-700 dark:text-emerald-300",
                    "{fb}"
                }
            }

            // Joined Federations Section
            section { class: "rounded-2xl border border-border bg-card p-5 space-y-4",
                div { class: "flex items-center justify-between gap-2",
                    h2 { class: "text-sm font-semibold text-foreground",
                        "Joined SIP-0002 Federations ({federations.len()})"
                    }
                    span { class: "text-[11px] text-muted-foreground",
                        "ML-DSA-65 BFT · Winterfell STARKs"
                    }
                }

                if federations.is_empty() {
                    div { class: "rounded-xl border border-dashed border-border p-6 text-center space-y-2",
                        p { class: "text-sm font-medium text-foreground",
                            "No Scruple federations joined yet"
                        }
                        p { class: "text-xs text-muted-foreground",
                            "Join a SIP-0002 federation (e.g. {DEFAULT_FEDERATION_URL}) to mint, send, receive, and tip private Scruple eCash."
                        }
                    }
                } else {
                    div { class: "space-y-3",
                        for fed in federations.iter() {
                            {
                                let fed_id = fed.federation_id.clone();
                                let fed_id_migrate = fed_id.clone();
                                let fed_id_restore = fed_id.clone();
                                let fed_id_remove = fed_id.clone();
                                let fed_id_proxy = fed_id.clone();
                                let fed_id_proxy_save = fed_id.clone();
                                let current_proxy = fed.cors_proxy_url.clone().unwrap_or_default();
                                let primary_url = fed
                                    .guardian_urls
                                    .first()
                                    .cloned()
                                    .unwrap_or_else(|| "Unknown gateway".to_string());
                                let cap_pct = if fed.soft_balance_cap_grains > 0 {
                                    ((fed.unspent_grains as f64 / fed.soft_balance_cap_grains as f64) * 100.0)
                                        .min(100.0)
                                } else {
                                    0.0
                                };
                                let is_editing_proxy =
                                    editing_proxy_fed.read().as_deref() == Some(fed_id.as_str());
                                let can_remove =
                                    fed.unspent_grains == 0 && fed.pending_send_grains == 0 && fed.pending_melt_grains == 0;

                                rsx! {
                                    div {
                                        key: "{fed_id}",
                                        class: "rounded-xl border border-border/80 bg-muted/20 p-4 space-y-3",
                                        div { class: "flex flex-wrap items-start justify-between gap-3",
                                            div { class: "space-y-1 min-w-0",
                                                div { class: "flex items-center gap-2",
                                                    span { class: "text-sm font-semibold text-foreground font-mono",
                                                        "{truncate_mid(&fed_id, 10, 8)}"
                                                    }
                                                    span { class: "text-[11px] px-2 py-0.5 rounded-full bg-teal-500/12 text-teal-700 dark:text-teal-300 font-medium",
                                                        "{fed.unspent_note_count} notes"
                                                    }
                                                }
                                                p { class: "text-xs text-muted-foreground break-all",
                                                    "{primary_url}"
                                                }
                                                if let Some(ref p) = fed.cors_proxy_url {
                                                    p { class: "text-[11px] text-sky-600 dark:text-sky-400 break-all",
                                                        "CORS Proxy: {p}"
                                                    }
                                                }
                                            }
                                            div { class: "text-right shrink-0",
                                                div { class: "text-base font-bold font-mono text-foreground",
                                                    "{format_scruple_auto(fed.unspent_grains)}"
                                                }
                                                p { class: "text-[11px] text-muted-foreground",
                                                    "Swap fee: {format_grains_exact(fed.swap_fee_grains)}"
                                                }
                                            }
                                        }

                                        // Soft balance cap meter
                                        div { class: "space-y-1",
                                            div { class: "flex items-center justify-between text-[11px] text-muted-foreground",
                                                span { "Soft Balance Cap" }
                                                span { class: "font-mono",
                                                    "{format_scruple_auto(fed.unspent_grains)} / {format_scruple_auto(fed.soft_balance_cap_grains)}"
                                                }
                                            }
                                            div { class: "h-1.5 rounded-full bg-muted overflow-hidden",
                                                div {
                                                    class: "h-full rounded-full bg-teal-500 transition-all",
                                                    style: "width: {cap_pct:.1}%",
                                                }
                                            }
                                        }

                                        // Retired tree migration warning
                                        if fed.retired_tree_note_count > 0 {
                                            div { class: "rounded-lg border border-amber-500/40 bg-amber-500/10 p-3 flex flex-wrap items-center justify-between gap-2 text-xs",
                                                div { class: "flex items-center gap-2 text-amber-800 dark:text-amber-200",
                                                    AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                                                    span {
                                                        "{fed.retired_tree_note_count} note(s) ({format_scruple_auto(fed.retired_tree_grains)}) sit in a retired tree and should be migrated."
                                                    }
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: "px-3 py-1 rounded-lg bg-amber-500 text-white font-semibold hover:bg-amber-600 transition cursor-pointer",
                                                    onclick: move |_| {
                                                        let fid = fed_id_migrate.clone();
                                                        spawn(async move {
                                                            match scruple::migrate_retired_ecash_notes(&fid).await {
                                                                Ok(n) => action_feedback.set(Some(format!("Migrated {n} retired note(s) into the active tree."))),
                                                                Err(e) => action_feedback.set(Some(format!("Migration failed: {e}"))),
                                                            }
                                                        });
                                                    },
                                                    "Migrate Notes"
                                                }
                                            }
                                        }

                                        // Actions row
                                        div { class: "flex flex-wrap items-center gap-2 pt-1",
                                            button {
                                                r#type: "button",
                                                class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                                                onclick: move |_| {
                                                    let fid = fed_id_restore.clone();
                                                    spawn(async move {
                                                        match scruple::restore_ecash_federation(Some(&fid)).await {
                                                            Ok(sum) => action_feedback.set(Some(format!(
                                                                "Restored {} unspent note(s) ({}) across {} tree(s).",
                                                                sum.unspent_notes_restored,
                                                                format_scruple_auto(sum.restored_balance_grains),
                                                                sum.trees_scanned.len()
                                                            ))),
                                                            Err(e) => action_feedback.set(Some(format!("Restore failed: {e}"))),
                                                        }
                                                    });
                                                },
                                                RefreshIcon { class: "w-3 h-3".to_string() }
                                                "Restore from Seed"
                                            }
                                            button {
                                                r#type: "button",
                                                class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                                                onclick: move |_| {
                                                    if is_editing_proxy {
                                                        editing_proxy_fed.set(None);
                                                    } else {
                                                        proxy_input.set(current_proxy.clone());
                                                        editing_proxy_fed.set(Some(fed_id_proxy.clone()));
                                                    }
                                                },
                                                ShieldIcon { class: "w-3 h-3".to_string() }
                                                "CORS Proxy"
                                            }
                                            if can_remove {
                                                button {
                                                    r#type: "button",
                                                    class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-lg bg-destructive/10 hover:bg-destructive/20 text-destructive text-xs font-medium transition cursor-pointer ml-auto",
                                                    onclick: move |_| {
                                                        let fid = fed_id_remove.clone();
                                                        spawn(async move {
                                                            if let Err(e) = scruple::remove_federation(&fid).await {
                                                                action_feedback.set(Some(format!("Remove failed: {e}")));
                                                            }
                                                        });
                                                    },
                                                    TrashIcon { class: "w-3 h-3".to_string() }
                                                    "Remove"
                                                }
                                            }
                                        }

                                        // Inline CORS Proxy Editor
                                        if is_editing_proxy {
                                            div { class: "pt-2 border-t border-border/60 flex flex-col sm:flex-row gap-2",
                                                input {
                                                    r#type: "url",
                                                    class: "flex-1 px-3 py-1.5 rounded-lg border border-border bg-background text-xs text-foreground",
                                                    placeholder: "https://your-cors-proxy.example (leave blank for direct)",
                                                    value: "{proxy_input.read()}",
                                                    oninput: move |evt| proxy_input.set(evt.value()),
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: "px-3 py-1.5 rounded-lg bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 transition cursor-pointer",
                                                    onclick: move |_| {
                                                        let fid = fed_id_proxy_save.clone();
                                                        let val = proxy_input.peek().clone();
                                                        spawn(async move {
                                                            let opt = if val.trim().is_empty() { None } else { Some(val) };
                                                            match scruple::set_federation_cors_proxy(&fid, opt).await {
                                                                Ok(()) => {
                                                                    editing_proxy_fed.set(None);
                                                                    action_feedback.set(Some("Federation CORS proxy updated.".to_string()));
                                                                }
                                                                Err(e) => action_feedback.set(Some(format!("Proxy save failed: {e}"))),
                                                            }
                                                        });
                                                    },
                                                    "Save Proxy"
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

            // eCash Activity History
            section { class: "rounded-2xl border border-border bg-card p-5 space-y-3",
                h2 { class: "text-sm font-semibold text-foreground", "Recent eCash Activity" }
                if history.is_empty() {
                    p { class: "text-xs text-muted-foreground", "No eCash transactions recorded yet." }
                } else {
                    div { class: "divide-y divide-border/60",
                        for tx in history.iter().take(30) {
                            {
                                let (label, incoming) = match tx.kind {
                                    EcashTxKind::MintDeposit => ("Mint Deposit", true),
                                    EcashTxKind::Receive => ("Received eCash", true),
                                    EcashTxKind::SendBearer => ("Sent Bearer Token", false),
                                    EcashTxKind::SendTip => ("Sent Scruple Tip", false),
                                    EcashTxKind::MeltWithdraw => ("Melted to L1", false),
                                    EcashTxKind::TreeMigration => ("Tree Migration", true),
                                };
                                let sign = if incoming { "+" } else { "-" };
                                let tone = if incoming {
                                    "text-emerald-600 dark:text-emerald-400"
                                } else {
                                    "text-foreground"
                                };
                                rsx! {
                                    div {
                                        key: "{tx.id}",
                                        class: "py-2.5 flex items-center justify-between gap-3 text-xs",
                                        div { class: "min-w-0",
                                            p { class: "font-medium text-foreground truncate", "{label}" }
                                            if !tx.memo.is_empty() {
                                                p { class: "text-muted-foreground truncate", "{tx.memo}" }
                                            }
                                        }
                                        div { class: "text-right shrink-0",
                                            span { class: "font-mono font-semibold {tone}",
                                                "{sign}{format_scruple_auto(tx.amount_grains)}"
                                            }
                                            if tx.fee_grains > 0 {
                                                p { class: "text-[10px] font-mono text-muted-foreground",
                                                    "fee {format_grains_exact(tx.fee_grains)}"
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

            // ── Send eCash Modal ──
            if *show_send_modal.read() {
                Modal {
                    open: show_send_modal,
                    on_close: move |_| show_send_modal.set(false),
                    title: "Send SIP-0002 eCash".to_string(),
                    size: ModalSize::Md,
                    class: "p-5 rounded-2xl space-y-4".to_string(),
                    if let Some(ref token) = *created_token.read() {
                        div { class: "space-y-4 text-center",
                            p { class: "text-xs text-emerald-600 dark:text-emerald-400 font-semibold",
                                "Token created! Share this scashA token or QR code with the recipient."
                            }
                            div { class: "mx-auto w-56 h-56 p-2 bg-white rounded-xl border border-border",
                                QrCodeSvg {
                                    value: token.clone(),
                                    label: Some("Scruple eCash token QR".to_string()),
                                    class: Some("w-full h-full".to_string()),
                                }
                            }
                            div { class: "p-2.5 rounded-lg bg-muted/50 border border-border text-[11px] font-mono break-all text-left max-h-28 overflow-y-auto",
                                "{token}"
                            }
                            div { class: "flex flex-wrap items-center justify-center gap-2",
                                CopyButton {
                                    value: token.clone(),
                                    label: Some("Copy scashA Token".to_string()),
                                    icon: true,
                                }
                                {
                                    #[cfg(feature = "external_payment_uris")]
                                    {
                                        let href = format!("scash:{token}");
                                        rsx! {
                                            a {
                                                href: "{href}",
                                                class: "px-3 py-2 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition",
                                                "Open in Wallet App"
                                            }
                                        }
                                    }
                                    #[cfg(not(feature = "external_payment_uris"))]
                                    {
                                        rsx! {}
                                    }
                                }
                            }
                        }
                    } else {
                        div { class: "space-y-3",
                            if federations.len() > 1 {
                                div { class: "space-y-1",
                                    label { class: "text-xs font-medium text-foreground", "Federation" }
                                    select {
                                        class: "w-full px-3 py-2 rounded-lg border border-border bg-background text-xs text-foreground",
                                        value: "{send_fed.read()}",
                                        onchange: move |evt| send_fed.set(evt.value()),
                                        option { value: "", "Automatic (highest balance)" }
                                        for f in federations.iter() {
                                            option {
                                                key: "{f.federation_id}",
                                                value: "{f.federation_id}",
                                                "{truncate_mid(&f.federation_id, 8, 6)} — {format_scruple_auto(f.unspent_grains)}"
                                            }
                                        }
                                    }
                                }
                            }
                            div { class: "space-y-1",
                                div { class: "flex items-center justify-between",
                                    label { class: "text-xs font-medium text-foreground", "Amount" }
                                    button {
                                        r#type: "button",
                                        class: "text-[11px] font-medium text-primary hover:underline cursor-pointer",
                                        onclick: move |_| {
                                            let next = !*send_in_xsl.peek();
                                            send_in_xsl.set(next);
                                        },
                                        if *send_in_xsl.read() { "Unit: XSL (switch to grains)" } else { "Unit: grains (switch to XSL)" }
                                    }
                                }
                                input {
                                    r#type: "text",
                                    class: "w-full px-3 py-2 rounded-lg border border-border bg-background text-sm font-mono text-foreground",
                                    placeholder: if *send_in_xsl.read() { "e.g. 0.5" } else { "e.g. 50000" },
                                    value: "{send_amount.read()}",
                                    oninput: move |evt| send_amount.set(evt.value()),
                                }
                            }
                            div { class: "space-y-1",
                                label { class: "text-xs font-medium text-foreground", "Memo (optional)" }
                                input {
                                    r#type: "text",
                                    class: "w-full px-3 py-2 rounded-lg border border-border bg-background text-xs text-foreground",
                                    placeholder: "Coffee, tip, invoice ref…",
                                    value: "{send_memo.read()}",
                                    oninput: move |evt| send_memo.set(evt.value()),
                                }
                            }
                            div { class: "space-y-1",
                                label { class: "text-xs font-medium text-foreground",
                                    "Recipient SQIsign Lock Pubkey (optional — leave blank for Bearer)"
                                }
                                input {
                                    r#type: "text",
                                    class: "w-full px-3 py-2 rounded-lg border border-border bg-background text-xs font-mono text-foreground",
                                    placeholder: "166-char hex SQIsign pubkey for P2PK lock",
                                    value: "{send_p2pk_hex.read()}",
                                    oninput: move |evt| send_p2pk_hex.set(evt.value()),
                                }
                            }
                            if !send_p2pk_hex.read().trim().is_empty() {
                                div { class: "space-y-1",
                                    label { class: "text-xs font-medium text-foreground",
                                        "Refund Locktime Unix secs (optional, 0 = irrevocable)"
                                    }
                                    input {
                                        r#type: "number",
                                        class: "w-full px-3 py-2 rounded-lg border border-border bg-background text-xs font-mono text-foreground",
                                        placeholder: "0",
                                        value: "{send_locktime.read()}",
                                        oninput: move |evt| send_locktime.set(evt.value()),
                                    }
                                }
                            }
                            if let Some(ref err) = *send_error.read() {
                                p { class: "text-xs text-destructive", "{err}" }
                            }
                            button {
                                r#type: "button",
                                disabled: *send_busy.read(),
                                class: "w-full py-2.5 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 disabled:opacity-50 transition cursor-pointer",
                                onclick: move |_| {
                                    let amt_raw = send_amount.peek().clone();
                                    let in_xsl = *send_in_xsl.peek();
                                    let memo = send_memo.peek().clone();
                                    let fed = send_fed.peek().clone();
                                    let p2pk_raw = send_p2pk_hex.peek().trim().to_string();
                                    let locktime_raw = send_locktime.peek().trim().to_string();
                                    let grains = match parse_scruple_input_to_grains(&amt_raw, in_xsl) {
                                        Ok(g) => g,
                                        Err(e) => {
                                            send_error.set(Some(e));
                                            return;
                                        }
                                    };
                                    send_busy.set(true);
                                    send_error.set(None);
                                    spawn(async move {
                                        let fed_opt = if fed.is_empty() { None } else { Some(fed.as_str()) };
                                        let res = if p2pk_raw.is_empty() {
                                            scruple::send_ecash_bearer(fed_opt, grains, &memo).await
                                        } else {
                                            match hex::decode(&p2pk_raw)
                                                .map_err(|e| format!("Invalid SQIsign hex: {e}"))
                                                .and_then(|b| {
                                                    let arr: [u8; PK_LEN] = b.try_into().map_err(|_| {
                                                        format!("SQIsign pubkey must be {PK_LEN} bytes (166 hex chars)")
                                                    })?;
                                                    Ok(arr)
                                                }) {
                                                Ok(pk) => {
                                                    let lt = locktime_raw.parse::<u64>().unwrap_or(0);
                                                    scruple::send_ecash_p2pk(fed_opt, grains, pk, lt, None, &memo).await
                                                }
                                                Err(e) => Err(e),
                                            }
                                        };
                                        match res {
                                            Ok(sent) => created_token.set(Some(sent.token)),
                                            Err(e) => send_error.set(Some(e)),
                                        }
                                        send_busy.set(false);
                                    });
                                },
                                if *send_busy.read() { "Proving STARK & Creating Token…" } else { "Create eCash Token" }
                            }
                        }
                    }
                }
            }

            // ── Receive eCash Modal ──
            if *show_receive_modal.read() {
                Modal {
                    open: show_receive_modal,
                    on_close: move |_| show_receive_modal.set(false),
                    title: "Receive SIP-0002 eCash Token".to_string(),
                    size: ModalSize::Md,
                    class: "p-5 rounded-2xl space-y-4".to_string(),
                    div { class: "space-y-3",
                        textarea {
                            class: "w-full min-h-[100px] p-3 rounded-xl border border-border bg-background text-xs font-mono text-foreground",
                            placeholder: "Paste scashA... token (or scash: URI)…",
                            value: "{recv_token.read()}",
                            oninput: move |evt| {
                                recv_token.set(evt.value());
                                recv_error.set(None);
                                recv_success.set(None);
                            },
                        }
                        if let Some(ref preview) = recv_preview {
                            match preview {
                                Ok(tok) => {
                                    let lock_label = match tok.notes.first().map(|n| &n.lock) {
                                        Some(DecodedLock::P2pk { .. }) => "P2PK Locked (SQIsign)",
                                        Some(DecodedLock::Htlc { .. }) => "HTLC Locked",
                                        _ => "Bearer (unconditional)",
                                    };
                                    rsx! {
                                        div { class: "rounded-xl border border-teal-500/30 bg-teal-500/5 p-3 space-y-1 text-xs",
                                            div { class: "flex items-center justify-between",
                                                span { class: "font-semibold text-foreground", "Offline Token Preview" }
                                                span { class: "font-mono font-bold text-teal-600 dark:text-teal-400",
                                                    "{format_scruple_auto(tok.total_grains)}"
                                                }
                                            }
                                            p { class: "text-muted-foreground font-mono",
                                                "Federation: {truncate_mid(&tok.fed_id_hex, 10, 8)} · {tok.notes.len()} note(s) · {lock_label}"
                                            }
                                            if !tok.memo.is_empty() {
                                                p { class: "text-foreground", "Memo: {tok.memo}" }
                                            }
                                        }
                                    }
                                }
                                Err(e) => rsx! {
                                    p { class: "text-xs text-destructive", "Invalid token: {e}" }
                                },
                            }
                        }
                        if let Some(ref err) = *recv_error.read() {
                            p { class: "text-xs text-destructive", "{err}" }
                        }
                        if let Some(ref ok) = *recv_success.read() {
                            p { class: "text-xs text-emerald-600 dark:text-emerald-400 font-medium", "{ok}" }
                        }
                        button {
                            r#type: "button",
                            disabled: *recv_busy.read() || recv_token.read().trim().is_empty(),
                            class: "w-full py-2.5 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 disabled:opacity-50 transition cursor-pointer",
                            onclick: move |_| {
                                let raw = recv_token.peek().clone();
                                recv_busy.set(true);
                                recv_error.set(None);
                                recv_success.set(None);
                                spawn(async move {
                                    match scruple::receive_ecash_token(&raw).await {
                                        Ok(note) => {
                                            recv_success.set(Some(format!(
                                                "Claimed {} via STARK swap-on-receipt!",
                                                format_scruple_auto(note.amount)
                                            )));
                                            recv_token.set(String::new());
                                        }
                                        Err(e) => recv_error.set(Some(e)),
                                    }
                                    recv_busy.set(false);
                                });
                            },
                            if *recv_busy.read() { "Proving STARK & Claiming…" } else { "Claim & Swap to My Wallet" }
                        }
                    }
                }
            }

            // ── Join Federation Modal ──
            if *show_join_modal.read() {
                Modal {
                    open: show_join_modal,
                    on_close: move |_| show_join_modal.set(false),
                    title: "Join SIP-0002 Federation".to_string(),
                    size: ModalSize::Md,
                    class: "p-5 rounded-2xl space-y-4".to_string(),
                    div { class: "space-y-3",
                        div { class: "space-y-1",
                            label { class: "text-xs font-medium text-foreground", "Federation Gateway URL" }
                            input {
                                r#type: "url",
                                class: "w-full px-3 py-2 rounded-lg border border-border bg-background text-xs text-foreground",
                                value: "{join_url.read()}",
                                oninput: move |evt| join_url.set(evt.value()),
                            }
                        }
                        div { class: "space-y-1",
                            label { class: "text-xs font-medium text-foreground", "Optional Web CORS Proxy URL" }
                            input {
                                r#type: "url",
                                class: "w-full px-3 py-2 rounded-lg border border-border bg-background text-xs text-foreground",
                                placeholder: "Leave blank on Desktop/Android or CORS-enabled gateways",
                                value: "{join_proxy.read()}",
                                oninput: move |evt| join_proxy.set(evt.value()),
                            }
                        }
                        if let Some(ref err) = *join_error.read() {
                            p { class: "text-xs text-destructive", "{err}" }
                        }
                        button {
                            r#type: "button",
                            disabled: *join_busy.read(),
                            class: "w-full py-2.5 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 disabled:opacity-50 transition cursor-pointer",
                            onclick: move |_| {
                                let url = join_url.peek().trim().to_string();
                                let proxy = join_proxy.peek().trim().to_string();
                                join_busy.set(true);
                                join_error.set(None);
                                spawn(async move {
                                    let p_opt = if proxy.is_empty() { None } else { Some(proxy.as_str()) };
                                    match scruple::join_federation(&url, p_opt).await {
                                        Ok(fed_hex) => {
                                            action_feedback.set(Some(format!(
                                                "Joined federation {}",
                                                truncate_mid(&fed_hex, 10, 8)
                                            )));
                                            show_join_modal.set(false);
                                        }
                                        Err(e) => join_error.set(Some(e)),
                                    }
                                    join_busy.set(false);
                                });
                            },
                            if *join_busy.read() { "Verifying Guardian Quorum…" } else { "Join Federation" }
                        }
                    }
                }
            }

            // ── External Deposit Quote Modal ──
            if *show_quote_modal.read() {
                Modal {
                    open: show_quote_modal,
                    on_close: move |_| show_quote_modal.set(false),
                    title: "Deposit from External L1 Wallet".to_string(),
                    size: ModalSize::Md,
                    class: "p-5 rounded-2xl space-y-4".to_string(),
                    if let Some(ref quote) = *active_quote.read() {
                        div { class: "space-y-3 text-center",
                            p { class: "text-xs text-muted-foreground",
                                "Send exactly {format_scruple_auto(quote.amount_grains)} to this federation v2 multisig vault address. Notes claim automatically after confirmation."
                            }
                            div { class: "mx-auto w-52 h-52 p-2 bg-white rounded-xl border border-border",
                                QrCodeSvg {
                                    value: quote.address.clone(),
                                    label: Some("Scruple vault deposit address QR".to_string()),
                                    class: Some("w-full h-full".to_string()),
                                }
                            }
                            div { class: "p-2.5 rounded-lg bg-muted/50 border border-border text-xs font-mono break-all",
                                "{quote.address}"
                            }
                            CopyButton {
                                value: quote.address.clone(),
                                label: Some("Copy Vault Address".to_string()),
                                icon: true,
                            }
                        }
                    } else {
                        div { class: "space-y-3",
                            if federations.len() > 1 {
                                select {
                                    class: "w-full px-3 py-2 rounded-lg border border-border bg-background text-xs text-foreground",
                                    value: "{quote_fed.read()}",
                                    onchange: move |evt| quote_fed.set(evt.value()),
                                    option { value: "", "Default Federation" }
                                    for f in federations.iter() {
                                        option {
                                            key: "{f.federation_id}",
                                            value: "{f.federation_id}",
                                            "{truncate_mid(&f.federation_id, 10, 8)}"
                                        }
                                    }
                                }
                            }
                            div { class: "space-y-1",
                                div { class: "flex items-center justify-between",
                                    label { class: "text-xs font-medium text-foreground", "Deposit Amount" }
                                    button {
                                        r#type: "button",
                                        class: "text-[11px] font-medium text-primary hover:underline cursor-pointer",
                                        onclick: move |_| {
                                            let next = !*quote_in_xsl.peek();
                                            quote_in_xsl.set(next);
                                        },
                                        if *quote_in_xsl.read() { "Unit: XSL" } else { "Unit: grains" }
                                    }
                                }
                                input {
                                    r#type: "text",
                                    class: "w-full px-3 py-2 rounded-lg border border-border bg-background text-sm font-mono text-foreground",
                                    placeholder: if *quote_in_xsl.read() { "e.g. 1.0" } else { "e.g. 100000000" },
                                    value: "{quote_amount.read()}",
                                    oninput: move |evt| quote_amount.set(evt.value()),
                                }
                            }
                            if let Some(ref err) = *quote_error.read() {
                                p { class: "text-xs text-destructive", "{err}" }
                            }
                            button {
                                r#type: "button",
                                disabled: *quote_busy.read(),
                                class: "w-full py-2.5 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 disabled:opacity-50 transition cursor-pointer",
                                onclick: move |_| {
                                    let raw = quote_amount.peek().clone();
                                    let in_xsl = *quote_in_xsl.peek();
                                    let fed = quote_fed.peek().clone();
                                    let grains = match parse_scruple_input_to_grains(&raw, in_xsl) {
                                        Ok(g) => g,
                                        Err(e) => {
                                            quote_error.set(Some(e));
                                            return;
                                        }
                                    };
                                    quote_busy.set(true);
                                    quote_error.set(None);
                                    spawn(async move {
                                        let fed_opt = if fed.is_empty() { None } else { Some(fed.as_str()) };
                                        match scruple::request_mint_quote(fed_opt, grains).await {
                                            Ok(q) => active_quote.set(Some(q)),
                                            Err(e) => quote_error.set(Some(e)),
                                        }
                                        quote_busy.set(false);
                                    });
                                },
                                if *quote_busy.read() { "Verifying Guardian Signatures…" } else { "Request Deposit Quote" }
                            }
                        }
                    }
                }
            }
        }
    }
}
