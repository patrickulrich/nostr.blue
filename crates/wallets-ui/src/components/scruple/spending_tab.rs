//! Spending Tab (Instant Private SIP-0002 eCash) for `/scruplewallet`:
//! - Send (`Compose -> Proving -> Ready QR + Copy + Cancel & Reclaim`) + ScruplePay request checkout
//! - Receive (`Input -> Offline Preview & Explicit Unknown-Mint Consent -> Claiming -> Success`)
//! - Waiting to Be Claimed (outgoing bearer token manager with on-demand QR/Copy & 1-click Reclaim)

use dioxus::core::use_drop;
use dioxus::prelude::*;
use nostrblue_protocol::scruple_tips::format_grains_exact;
use nostrblue_protocol::scruple_types::{
    decode_token_offline, DecodedLock, OutgoingTokenStatus, MAX_MEMO_LEN,
};
use nostrblue_ui::{Modal, ModalBody, ModalSize};
use zeroize::{Zeroize, Zeroizing};

use super::{
    federation_display_name, format_scruple_unit, parse_scruple_input_to_grains, truncate_mid,
    HtlcCreatePanel, HtlcInvoiceModal, ScruplePrefillAction,
};
use crate::components::copy_button::CopyButton;
use crate::components::icons::{
    AlertTriangleIcon, CheckCircleIcon, ClockIcon, DownloadIcon, LockIcon, QrCodeIcon, RefreshIcon,
    SendIcon,
};
use crate::components::QrCodeSvg;
use crate::stores::scruple::signals::OutgoingTokenSummary;
use crate::stores::scruple::{
    self, ScrupleDisplayUnit, ScrupleWalletStoreStoreExt, SCRUPLE_WALLET,
};
use crate::utils::format::format_relative_time_or;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SpendingSubTab {
    Send,
    Receive,
    Waiting,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SendMode {
    Bearer,
    Htlc,
}

#[derive(Clone, Debug)]
struct ReadyOutgoingView {
    token: Zeroizing<String>,
    amount_grains: u64,
    fee_grains: u64,
    outgoing_id: Option<String>,
}

/// Strictly attested BFT epoch clock status for a timelocked HTLC/P2PK output (`P1-29`, `P2-30`).
///
/// NEVER falls back to local wall-clock time: `Unknown` forces an explicit attested mint sync
/// before disabling Claim or Refund controls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HtlcClockStatus {
    NoExpiry,
    Unknown,
    Expired,
    Active { remaining_mins: u64 },
}

/// Receiver-side HTLC Claim gate derived strictly from attested BFT mint time (`P2-30`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HtlcClaimClockState {
    Open,
    NeedsClockSync,
    Expired,
}

/// Sender-side HTLC/P2PK Refund gate derived strictly from attested BFT mint time (`P2-30`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HtlcRefundClockState {
    NoExpiry,
    NeedsClockSync,
    Locked { remaining_mins: u64 },
    Open,
}

/// Classification of an outgoing token snapshot for Waiting / In-Flight actions (`P0-12`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OutgoingTokenActionKind {
    Bearer,
    Htlc,
    P2pkRefundable,
    P2pkIrrevocable,
}

pub(super) fn evaluate_htlc_attested_clock(
    synced_epoch_ts: Option<u64>,
    locktime: u64,
) -> HtlcClockStatus {
    if locktime == 0 {
        return HtlcClockStatus::NoExpiry;
    }
    match synced_epoch_ts.filter(|&ts| ts > 0) {
        None => HtlcClockStatus::Unknown,
        Some(attested_ts) if attested_ts >= locktime => HtlcClockStatus::Expired,
        Some(attested_ts) => HtlcClockStatus::Active {
            remaining_mins: locktime.saturating_sub(attested_ts).div_ceil(60),
        },
    }
}

pub(super) fn evaluate_htlc_claim_clock(
    synced_epoch_ts: Option<u64>,
    locktime: u64,
) -> HtlcClaimClockState {
    match evaluate_htlc_attested_clock(synced_epoch_ts, locktime) {
        HtlcClockStatus::NoExpiry | HtlcClockStatus::Active { .. } => HtlcClaimClockState::Open,
        HtlcClockStatus::Unknown => HtlcClaimClockState::NeedsClockSync,
        HtlcClockStatus::Expired => HtlcClaimClockState::Expired,
    }
}

pub(super) fn evaluate_htlc_refund_clock(
    synced_epoch_ts: Option<u64>,
    locktime: u64,
) -> HtlcRefundClockState {
    match evaluate_htlc_attested_clock(synced_epoch_ts, locktime) {
        HtlcClockStatus::NoExpiry => HtlcRefundClockState::NoExpiry,
        HtlcClockStatus::Unknown => HtlcRefundClockState::NeedsClockSync,
        HtlcClockStatus::Active { remaining_mins } => {
            HtlcRefundClockState::Locked { remaining_mins }
        }
        HtlcClockStatus::Expired => HtlcRefundClockState::Open,
    }
}

pub(super) fn classify_outgoing_token(tok: &OutgoingTokenSummary) -> OutgoingTokenActionKind {
    if !tok.has_lock_descriptor {
        return OutgoingTokenActionKind::Bearer;
    }
    if tok.htlc_hash_alg.is_some() || tok.htlc_digest_hex.is_some() {
        return OutgoingTokenActionKind::Htlc;
    }
    if tok.locktime.unwrap_or(0) > 0 {
        OutgoingTokenActionKind::P2pkRefundable
    } else {
        OutgoingTokenActionKind::P2pkIrrevocable
    }
}

#[component]
pub fn ScrupleSpendingTab(
    prefill: Signal<Option<ScruplePrefillAction>>,
    on_open_qr_scanner: EventHandler<()>,
) -> Element {
    let store = SCRUPLE_WALLET.resolve();
    let unit = store.prefs().read().display_unit;
    let feds = store.federations().read().clone();
    let max_quotes = store.max_quotes().read().clone();
    let outgoing_tokens = store.outgoing_tokens().read().clone();
    let htlc_invoices_count = store.htlc_invoices().read().len();
    let my_tip_pk = store.tip_sqisign_pk().read().clone();
    let all_tip_pks = store.all_tip_sqisign_pks().read().clone();
    let owned_tip_pks: Vec<String> = if !all_tip_pks.is_empty() {
        all_tip_pks
    } else {
        my_tip_pk.into_iter().collect()
    };

    let mut sub_tab = use_signal(|| SpendingSubTab::Send);
    let mut send_mode = use_signal(|| SendMode::Bearer);
    let mut htlc_invoice_modal_open = use_signal(|| false);

    // Send state
    let mut send_fed = use_signal(String::new);
    let mut send_amount = use_signal(String::new);
    let mut send_memo = use_signal(String::new);
    let mut send_busy = use_signal(|| false);
    let mut send_error = use_signal(|| Option::<String>::None);
    let mut send_ready = use_signal(|| Option::<ReadyOutgoingView>::None);
    let mut checkout_banner = use_signal(|| Option::<String>::None);
    let mut checkout_req_fed = use_signal(|| Option::<(String, Option<String>)>::None);
    let mut checkout_joining_mint = use_signal(|| false);
    let mut consolidating_notes = use_signal(|| false);

    // Receive state
    let mut rx_input = use_signal(String::new);
    let mut rx_trust_unknown = use_signal(|| false);
    let mut rx_htlc_preimage = use_signal(|| Zeroizing::new(String::new()));
    let mut rx_busy = use_signal(|| false);
    let mut rx_error = use_signal(|| Option::<String>::None);
    let mut rx_success = use_signal(|| Option::<u64>::None);

    // Waiting/Outgoing modal state
    let mut inspect_modal_open = use_signal(|| false);
    let mut inspect_token_str = use_signal(|| Zeroizing::new(String::new()));
    let mut inspect_amount = use_signal(|| 0u64);
    let mut waiting_busy_id = use_signal(|| Option::<String>::None);
    let mut waiting_msg = use_signal(|| Option::<Result<String, String>>::None);
    let mut clock_syncing = use_signal(|| false);

    use_drop(move || {
        if let Ok(mut g) = rx_htlc_preimage.try_write() {
            g.zeroize();
        }
        if let Ok(mut g) = inspect_token_str.try_write() {
            g.zeroize();
        }
        if let Ok(mut g) = send_ready.try_write() {
            if let Some(ref mut ready) = *g {
                ready.token.zeroize();
            }
            *g = None;
        }
    });

    // Consume cross-tab prefill intents reactively.
    use_effect(move || {
        let action = prefill.read().clone();
        match action {
            Some(ScruplePrefillAction::OpenSpendingSend) => {
                sub_tab.set(SpendingSubTab::Send);
                send_ready.set(None);
                checkout_banner.set(None);
                checkout_req_fed.set(None);
                prefill.set(None);
            }
            Some(ScruplePrefillAction::OpenSpendingReceive) => {
                sub_tab.set(SpendingSubTab::Receive);
                rx_success.set(None);
                rx_error.set(None);
                prefill.set(None);
            }
            Some(ScruplePrefillAction::ReceiveEcashToken(tok)) => {
                sub_tab.set(SpendingSubTab::Receive);
                rx_input.set(tok);
                rx_trust_unknown.set(false);
                rx_success.set(None);
                rx_error.set(None);
                prefill.set(None);
            }
            Some(ScruplePrefillAction::PayEcashRequest {
                fed_id,
                amount_grains,
                mint_url,
                memo,
            }) => {
                sub_tab.set(SpendingSubTab::Send);
                send_fed.set(fed_id.clone());
                if let Some(g) = amount_grains {
                    let cur_unit = SCRUPLE_WALLET.resolve().prefs().peek().display_unit;
                    let formatted = match cur_unit {
                        ScrupleDisplayUnit::Xsl => {
                            nostrblue_protocol::scruple_tips::format_xsl_number(g).replace(',', "")
                        }
                        ScrupleDisplayUnit::Grains => g.to_string(),
                    };
                    send_amount.set(formatted);
                }
                if let Some(m) = memo {
                    send_memo.set(m);
                }
                let hint = mint_url
                    .as_ref()
                    .map(|u| format!(" ({u})"))
                    .unwrap_or_default();
                checkout_req_fed.set(Some((fed_id.clone(), mint_url)));
                checkout_banner.set(Some(format!(
                    "ScruplePay unlocked bearer request for mint {}{hint} (1-note active-tree token)",
                    truncate_mid(&fed_id, 10, 6)
                )));
                send_ready.set(None);
                prefill.set(None);
            }
            _ => {}
        }
    });

    let active_fed = {
        let sel = send_fed.read().clone();
        if !sel.is_empty() {
            feds.iter().find(|f| f.federation_id == sel).cloned()
        } else {
            feds.iter().max_by_key(|f| f.unspent_grains).cloned()
        }
    };
    let active_max_quote = active_fed
        .as_ref()
        .and_then(|f| max_quotes.get(&f.federation_id))
        .map(|q| q.send_max)
        .unwrap_or_default();

    let unclaimed_count = outgoing_tokens
        .iter()
        .filter(|t| t.status == OutgoingTokenStatus::Unclaimed)
        .count();

    // Instant offline preview for pasted receive token.
    let rx_raw_trimmed = rx_input.read().trim().to_string();
    let rx_preview = if rx_raw_trimmed.is_empty() {
        None
    } else {
        Some(decode_token_offline(&rx_raw_trimmed))
    };

    let in_xsl = unit == ScrupleDisplayUnit::Xsl;

    rsx! {
        div { class: "space-y-4",
            // Sub-tab segmented switcher
            div { class: "inline-flex items-center p-1 rounded-xl bg-muted/60 border border-border/70 gap-1",
                for (tab, label, badge) in [
                    (SpendingSubTab::Send, "Send", 0usize),
                    (SpendingSubTab::Receive, "Receive", 0usize),
                    (SpendingSubTab::Waiting, "Waiting", unclaimed_count),
                ] {
                    {
                        let active = *sub_tab.read() == tab;
                        rsx! {
                            button {
                                key: "{label}",
                                r#type: "button",
                                class: if active {
                                    "inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-lg bg-background text-foreground shadow-xs text-xs font-semibold transition cursor-pointer"
                                } else {
                                    "inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-lg text-muted-foreground hover:text-foreground text-xs font-medium transition cursor-pointer"
                                },
                                onclick: move |_| sub_tab.set(tab),
                                span { "{label}" }
                                if badge > 0 {
                                    span { class: "px-1.5 py-0.2 rounded-full bg-teal-500/15 text-teal-700 dark:text-teal-300 text-[10px] font-bold tabular-nums",
                                        "{badge}"
                                    }
                                }
                            }
                        }
                    }
                }
            }

            match *sub_tab.read() {
                SpendingSubTab::Send => rsx! {
                    section { class: "rounded-2xl border border-border bg-card p-5 space-y-4",
                        if send_ready.read().is_none() {
                            div { class: "inline-flex items-center p-0.5 rounded-xl bg-muted/60 border border-border/70 gap-1",
                                button {
                                    r#type: "button",
                                    class: if *send_mode.read() == SendMode::Bearer {
                                        "px-3 py-1 rounded-lg bg-background text-foreground shadow-xs text-[11px] font-semibold cursor-pointer"
                                    } else {
                                        "px-3 py-1 rounded-lg text-muted-foreground hover:text-foreground text-[11px] font-medium cursor-pointer"
                                    },
                                    onclick: move |_| send_mode.set(SendMode::Bearer),
                                    "Bearer eCash"
                                }
                                button {
                                    r#type: "button",
                                    class: if *send_mode.read() == SendMode::Htlc {
                                        "inline-flex items-center gap-1 px-3 py-1 rounded-lg bg-background text-foreground shadow-xs text-[11px] font-semibold cursor-pointer"
                                    } else {
                                        "inline-flex items-center gap-1 px-3 py-1 rounded-lg text-muted-foreground hover:text-foreground text-[11px] font-medium cursor-pointer"
                                    },
                                    onclick: move |_| send_mode.set(SendMode::Htlc),
                                    LockIcon { class: "w-3 h-3 text-teal-500".to_string() }
                                    "HTLC Atomic Lock"
                                }
                            }
                        }

                        if *send_mode.read() == SendMode::Htlc && send_ready.read().is_none() {
                            HtlcCreatePanel {}
                        } else if let Some(ref ready) = *send_ready.read() {
                            // ── State 3: Ready QR + Copy + Cancel & Reclaim ──
                            {
                                let tok = ready.token.as_str().to_string();
                                let out_id = ready.outgoing_id.clone();
                                rsx! {
                                    div { class: "space-y-4 text-center",
                                        div { class: "inline-flex items-center gap-1.5 px-3 py-1 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 text-xs font-semibold",
                                            CheckCircleIcon { class: "w-4 h-4".to_string() }
                                            "Ready to Share · {format_scruple_unit(ready.amount_grains, unit)}"
                                        }
                                        p { class: "text-xs text-muted-foreground",
                                            "Anyone with this bearer token can claim it until you cancel & reclaim it. Fee paid: {format_grains_exact(ready.fee_grains)}."
                                        }
                                        div { class: "flex justify-center",
                                            div { class: "p-3 rounded-2xl bg-white border border-border shadow-xs",
                                                QrCodeSvg {
                                                    value: tok.clone(),
                                                    label: Some("Scruple eCash token QR".to_string()),
                                                    class: Some("w-52 h-52".to_string()),
                                                }
                                            }
                                        }
                                        div { class: "p-2.5 rounded-xl bg-muted/40 border border-border font-mono text-[11px] break-all text-left max-h-24 overflow-y-auto select-all",
                                            "{tok}"
                                        }
                                        div { class: "flex flex-wrap items-center justify-center gap-2",
                                            CopyButton {
                                                value: tok.clone(),
                                                label: Some("Copy Token".to_string()),
                                                class: Some("inline-flex items-center gap-1.5 px-4 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 transition cursor-pointer".to_string()),
                                                copied_class: Some("inline-flex items-center gap-1.5 px-4 py-2 rounded-xl bg-emerald-600 text-white text-xs font-semibold transition".to_string()),
                                                icon: true,
                                            }
                                            if let Some(oid) = out_id {
                                                button {
                                                    r#type: "button",
                                                    disabled: *send_busy.read(),
                                                    class: "px-3.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-semibold text-foreground transition cursor-pointer disabled:opacity-50",
                                                    onclick: move |_| {
                                                        let id = oid.clone();
                                                        send_busy.set(true);
                                                        send_error.set(None);
                                                        spawn(async move {
                                                            match scruple::reclaim_outgoing_token(&id).await {
                                                                Ok(_) => send_ready.set(None),
                                                                Err(e) => send_error.set(Some(e)),
                                                            }
                                                            send_busy.set(false);
                                                        });
                                                    },
                                                    if *send_busy.read() { "Reclaiming…" } else { "Cancel & Reclaim" }
                                                }
                                            }
                                            button {
                                                r#type: "button",
                                                class: "px-3.5 py-2 rounded-xl text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                                onclick: move |_| {
                                                    send_ready.set(None);
                                                    send_error.set(None);
                                                },
                                                "Create Another"
                                            }
                                        }
                                        if let Some(ref err) = *send_error.read() {
                                            p { class: "text-xs text-destructive", "{err}" }
                                        }
                                    }
                                }
                            }
                        } else {
                            // ── State 1 & 2: Compose / Proving ──
                            div { class: "flex items-center justify-between gap-2",
                                div { class: "flex items-center gap-2",
                                    SendIcon { class: "w-4 h-4 text-teal-500".to_string() }
                                    h2 { class: "text-sm font-semibold text-foreground",
                                        "Send Instant Private eCash"
                                    }
                                }
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1 text-xs font-medium text-teal-600 dark:text-teal-400 hover:underline cursor-pointer",
                                    onclick: move |_| on_open_qr_scanner.call(()),
                                    QrCodeIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Scan Pay Request"
                                }
                            }

                            if let Some(ref banner) = *checkout_banner.read() {
                                {
                                    let unjoined_mint = checkout_req_fed
                                        .read()
                                        .as_ref()
                                        .and_then(|(fid, url_opt)| {
                                            let already = feds
                                                .iter()
                                                .any(|f| f.federation_id.eq_ignore_ascii_case(fid));
                                            (!already).then(|| (fid.clone(), url_opt.clone()))
                                        });
                                    rsx! {
                                        div { class: "rounded-xl border border-teal-500/35 bg-teal-500/10 p-3 space-y-2 text-xs text-teal-800 dark:text-teal-200",
                                            p { "{banner}" }
                                            if let Some((exp_fid, Some(m_url))) = unjoined_mint {
                                                div { class: "flex flex-wrap items-center justify-between gap-2 pt-1 border-t border-teal-500/20",
                                                    span { class: "text-[11px] text-amber-800 dark:text-amber-200",
                                                        "Mint not joined yet — verify and join before generating bearer token."
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        disabled: *checkout_joining_mint.read(),
                                                        class: "px-2.5 py-1 rounded-lg bg-amber-600 hover:bg-amber-700 text-white text-[11px] font-semibold disabled:opacity-50 cursor-pointer shrink-0",
                                                        onclick: move |_| {
                                                            let u = m_url.clone();
                                                            let expected = exp_fid.clone();
                                                            checkout_joining_mint.set(true);
                                                            send_error.set(None);
                                                            spawn(async move {
                                                                match scruple::join_federation_pinned(&[u], None, Some(&expected)).await {
                                                                    Ok(joined) => {
                                                                        send_fed.set(joined);
                                                                    }
                                                                    Err(e) => send_error.set(Some(e)),
                                                                }
                                                                checkout_joining_mint.set(false);
                                                            });
                                                        },
                                                        if *checkout_joining_mint.read() {
                                                            "Verifying & Joining…"
                                                        } else {
                                                            "Verify & Join Federation"
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            if feds.is_empty() {
                                div { class: "rounded-xl border border-border bg-muted/30 p-4 text-xs text-muted-foreground",
                                    "No Scruple mint joined yet. Open Settings to join a federation."
                                }
                            } else {
                                if feds.len() > 1 {
                                    div { class: "space-y-1",
                                        label { class: "text-xs font-medium text-foreground", "From Mint" }
                                        select {
                                            class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground",
                                            value: "{send_fed.read()}",
                                            onchange: move |evt| send_fed.set(evt.value()),
                                            option { value: "", "Automatic (highest balance)" }
                                            for f in feds.iter() {
                                                option {
                                                    key: "{f.federation_id}",
                                                    value: "{f.federation_id}",
                                                    "{federation_display_name(f)} — {format_scruple_unit(f.unspent_grains, unit)}"
                                                }
                                            }
                                        }
                                    }
                                } else if let Some(ref fed) = active_fed {
                                    div { class: "flex items-center justify-between text-xs text-muted-foreground",
                                        span { "Mint: {federation_display_name(fed)}" }
                                        span { class: "font-mono tabular-nums",
                                            "Available: {format_scruple_unit(fed.unspent_grains, unit)}"
                                        }
                                    }
                                }

                                div { class: "space-y-1.5",
                                    div { class: "flex items-center justify-between gap-2",
                                        label { class: "text-xs font-medium text-foreground",
                                            if in_xsl { "Amount (XSL)" } else { "Amount (grains)" }
                                        }
                                        if active_max_quote.max_grains > 0 {
                                            button {
                                                r#type: "button",
                                                class: "text-[11px] font-semibold text-teal-600 dark:text-teal-400 hover:underline cursor-pointer tabular-nums",
                                                onclick: move |_| {
                                                    let max_g = active_max_quote.max_grains;
                                                    let formatted = if in_xsl {
                                                        nostrblue_protocol::scruple_tips::format_xsl_number(max_g)
                                                            .replace(',', "")
                                                    } else {
                                                        max_g.to_string()
                                                    };
                                                    send_amount.set(formatted);
                                                    send_error.set(None);
                                                },
                                                "Max: {format_scruple_unit(active_max_quote.max_grains, unit)}"
                                            }
                                        }
                                    }
                                    input {
                                        r#type: "text",
                                        class: "w-full px-3.5 py-2.5 rounded-xl border border-border bg-background text-base font-mono text-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                        placeholder: if in_xsl { "0.10" } else { "50000" },
                                        value: "{send_amount.read()}",
                                        oninput: move |evt| {
                                            send_amount.set(evt.value());
                                            send_error.set(None);
                                        },
                                    }
                                    if let Some(ref fed) = active_fed {
                                        div { class: "space-y-1.5",
                                            p { class: "text-[11px] text-muted-foreground tabular-nums",
                                                "Swap fee: {format_grains_exact(fed.swap_fee_grains)} · Max single send (4-note cap): {format_scruple_unit(fed.max_single_send_grains, unit)}"
                                                if active_max_quote.requires_consolidation {
                                                    " · auto-consolidates fragmented notes if needed"
                                                }
                                            }
                                            if fed.max_single_send_grains < fed.unspent_grains && fed.unspent_note_count > 1 {
                                                {
                                                    let fid_cons = fed.federation_id.clone();
                                                    rsx! {
                                                        div { class: "rounded-xl border border-amber-500/35 bg-amber-500/[0.06] px-3 py-2 flex flex-wrap items-center justify-between gap-2 text-[11px]",
                                                            span { class: "text-amber-800 dark:text-amber-200",
                                                                "Notes are fragmented across {fed.unspent_note_count} notes (single-swap max {format_scruple_unit(fed.max_single_send_grains, unit)} of {format_scruple_unit(fed.unspent_grains, unit)})."
                                                            }
                                                            button {
                                                                r#type: "button",
                                                                disabled: *consolidating_notes.read() || *send_busy.read(),
                                                                class: "px-2.5 py-1 rounded-lg bg-amber-600 hover:bg-amber-700 text-white font-semibold disabled:opacity-50 cursor-pointer shrink-0",
                                                                onclick: move |_| {
                                                                    let f = fid_cons.clone();
                                                                    consolidating_notes.set(true);
                                                                    send_error.set(None);
                                                                    spawn(async move {
                                                                        if let Err(e) = scruple::consolidate_ecash_notes(Some(&f)).await {
                                                                            send_error.set(Some(e));
                                                                        }
                                                                        consolidating_notes.set(false);
                                                                    });
                                                                },
                                                                if *consolidating_notes.read() { "Consolidating…" } else { "Consolidate Notes" }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }

                                {
                                    let memo_bytes = send_memo.read().len();
                                    let memo_too_long = memo_bytes > MAX_MEMO_LEN;
                                    let overflow_bytes = memo_bytes.saturating_sub(MAX_MEMO_LEN);
                                    rsx! {
                                        div { class: "space-y-1",
                                            div { class: "flex items-center justify-between gap-2",
                                                label { class: "text-xs font-medium text-foreground", "Memo (optional)" }
                                                span {
                                                    class: if memo_too_long {
                                                        "text-[11px] font-mono tabular-nums text-destructive font-semibold"
                                                    } else {
                                                        "text-[11px] font-mono tabular-nums text-muted-foreground"
                                                    },
                                                    "{memo_bytes}/{MAX_MEMO_LEN} bytes"
                                                }
                                            }
                                            input {
                                                r#type: "text",
                                                class: if memo_too_long {
                                                    "w-full px-3 py-2 rounded-xl border border-destructive bg-background text-xs text-foreground"
                                                } else {
                                                    "w-full px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground"
                                                },
                                                placeholder: "Coffee, split bill, invoice #…",
                                                value: "{send_memo.read()}",
                                                oninput: move |evt| {
                                                    send_memo.set(evt.value());
                                                    send_error.set(None);
                                                },
                                            }
                                            if memo_too_long {
                                                p { class: "text-[11px] text-destructive",
                                                    "Bearer token memos are limited to {MAX_MEMO_LEN} UTF-8 bytes ({overflow_bytes} bytes over)."
                                                }
                                            }
                                        }
                                    }
                                }

                                if let Some(ref err) = *send_error.read() {
                                    p { class: "text-xs text-destructive break-words", "{err}" }
                                }

                                button {
                                    r#type: "button",
                                    disabled: *send_busy.read() || send_memo.read().len() > MAX_MEMO_LEN,
                                    class: "w-full py-2.5 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 disabled:opacity-50 transition cursor-pointer",
                                    onclick: move |_| {
                                        let raw = send_amount.peek().clone();
                                        let fed = send_fed.peek().clone();
                                        let memo = send_memo.peek().clone();
                                        if memo.len() > MAX_MEMO_LEN {
                                            send_error.set(Some(format!(
                                                "Memo is {} UTF-8 bytes (maximum is {MAX_MEMO_LEN} bytes).",
                                                memo.len()
                                            )));
                                            return;
                                        }
                                        let grains = match parse_scruple_input_to_grains(&raw, in_xsl) {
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
                                            match scruple::send_ecash_bearer(fed_opt, grains, &memo).await {
                                                Ok(res) => {
                                                    let out_id = res.outgoing_id.or_else(|| {
                                                        SCRUPLE_WALLET
                                                            .resolve()
                                                            .outgoing_tokens()
                                                            .peek()
                                                            .first()
                                                            .filter(|t| {
                                                                t.status
                                                                    == OutgoingTokenStatus::Unclaimed
                                                            })
                                                            .map(|t| t.id.clone())
                                                    });
                                                    send_ready.set(Some(ReadyOutgoingView {
                                                        token: Zeroizing::new(res.token),
                                                        amount_grains: res.amount_grains,
                                                        fee_grains: res.fee_grains,
                                                        outgoing_id: out_id,
                                                    }));
                                                    send_amount.set(String::new());
                                                    send_memo.set(String::new());
                                                    checkout_banner.set(None);
                                                }
                                                Err(e) => send_error.set(Some(e)),
                                            }
                                            send_busy.set(false);
                                        });
                                    },
                                    if *send_busy.read() {
                                        "Generating STARK Proof…"
                                    } else {
                                        "Create Bearer eCash Token"
                                    }
                                }
                            }
                        }
                    }
                },

                SpendingSubTab::Receive => rsx! {
                    section { class: "rounded-2xl border border-border bg-card p-5 space-y-4",
                        div { class: "flex flex-wrap items-center justify-between gap-2",
                            div { class: "flex items-center gap-2",
                                DownloadIcon { class: "w-4 h-4 text-teal-500".to_string() }
                                h2 { class: "text-sm font-semibold text-foreground",
                                    "Receive & Claim eCash Token"
                                }
                            }
                            div { class: "flex items-center gap-3",
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-lg border border-teal-500/35 bg-teal-500/10 hover:bg-teal-500/18 text-teal-700 dark:text-teal-300 text-xs font-semibold transition cursor-pointer",
                                    onclick: move |_| htlc_invoice_modal_open.set(true),
                                    LockIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Generate HTLC Invoice"
                                    if htlc_invoices_count > 0 {
                                        span { class: "px-1.5 rounded-full bg-teal-600/20 text-[10px] font-bold tabular-nums",
                                            "{htlc_invoices_count}"
                                        }
                                    }
                                }
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1 text-xs font-medium text-teal-600 dark:text-teal-400 hover:underline cursor-pointer",
                                    onclick: move |_| on_open_qr_scanner.call(()),
                                    QrCodeIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Scan QR"
                                }
                            }
                        }

                        if let Some(claimed_amt) = *rx_success.read() {
                            div { class: "rounded-xl border border-emerald-500/40 bg-emerald-500/10 p-4 flex items-center justify-between gap-3",
                                div { class: "flex items-center gap-2.5",
                                    CheckCircleIcon { class: "w-5 h-5 text-emerald-600 dark:text-emerald-400 shrink-0".to_string() }
                                    div { class: "text-xs",
                                        p { class: "font-semibold text-emerald-700 dark:text-emerald-300",
                                            "Added {format_scruple_unit(claimed_amt, unit)} to Spending!"
                                        }
                                        p { class: "text-muted-foreground",
                                            "Swapped cleanly into a fresh private note backed by your 24-word key."
                                        }
                                    }
                                }
                                button {
                                    r#type: "button",
                                    class: "px-3 py-1.5 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium cursor-pointer",
                                    onclick: move |_| rx_success.set(None),
                                    "Done"
                                }
                            }
                        }

                        div { class: "space-y-2",
                            label { class: "text-xs font-medium text-foreground block",
                                "Paste a scashA… bearer or P2PK token"
                            }
                            textarea {
                                class: "w-full min-h-[92px] p-3 rounded-xl border border-border bg-background text-xs font-mono text-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                placeholder: "scashA…",
                                value: "{rx_input.read()}",
                                oninput: move |evt| {
                                    rx_input.set(evt.value());
                                    rx_trust_unknown.set(false);
                                    rx_error.set(None);
                                    rx_success.set(None);
                                },
                            }
                        }

                        // Instant Zero-Network Offline Preview
                        if let Some(ref preview_res) = rx_preview {
                            match preview_res {
                                Ok(tok) => {
                                    let matched_fed = feds
                                        .iter()
                                        .find(|f| f.federation_id.eq_ignore_ascii_case(&tok.fed_id_hex));
                                    let fed_joined = matched_fed.is_some();
                                    let synced_epoch_ts = matched_fed
                                        .map(|f| f.synced_epoch_timestamp)
                                        .filter(|&ts| ts > 0);
                                    let is_htlc_sha256 = tok
                                        .notes
                                        .iter()
                                        .any(|n| matches!(n.lock, DecodedLock::HtlcSha256 { .. }));
                                    let is_htlc = tok.notes.iter().any(|n| {
                                        matches!(
                                            n.lock,
                                            DecodedLock::Htlc { .. } | DecodedLock::HtlcSha256 { .. }
                                        )
                                    });
                                    let lock_mismatch = !owned_tip_pks.is_empty()
                                        && tok.notes.iter().any(|n| match &n.lock {
                                            DecodedLock::P2pk { receiver_pk_hex, .. } => !owned_tip_pks
                                                .iter()
                                                .any(|mine| mine.eq_ignore_ascii_case(receiver_pk_hex)),
                                            _ => false,
                                        });
                                    let htlc_info = tok.notes.first().and_then(|n| match &n.lock {
                                        DecodedLock::Htlc {
                                            htlc_digest_hex,
                                            receiver_pk_hex,
                                            locktime,
                                            refund_pk_hex,
                                            ..
                                        }
                                        | DecodedLock::HtlcSha256 {
                                            htlc_digest_hex,
                                            receiver_pk_hex,
                                            locktime,
                                            refund_pk_hex,
                                            ..
                                        } => Some((
                                            htlc_digest_hex.clone(),
                                            receiver_pk_hex.clone(),
                                            *locktime,
                                            refund_pk_hex.clone(),
                                        )),
                                        _ => None,
                                    });
                                    let lock_badge = if is_htlc_sha256 {
                                        "HTLC (SHA-256)"
                                    } else if is_htlc {
                                        "HTLC Atomic Lock"
                                    } else if tok.notes.iter().any(|n| matches!(n.lock, DecodedLock::P2pk { .. })) {
                                        if lock_mismatch {
                                            "P2PK locked (check key)"
                                        } else {
                                            "P2PK locked to your wallet"
                                        }
                                    } else {
                                        "Bearer eCash"
                                    };
                                    let gw_url = tok.gateway_url.clone();
                                    let expected_fed_id = tok.fed_id_hex.clone();
                                    rsx! {
                                        div { class: "rounded-xl border border-teal-500/30 bg-teal-500/[0.06] p-4 space-y-2.5 text-xs",
                                            div { class: "flex items-center justify-between gap-2",
                                                span { class: "text-base font-bold font-mono text-foreground tabular-nums",
                                                    "{format_scruple_unit(tok.total_grains, unit)}"
                                                }
                                                span { class: "px-2 py-0.5 rounded-full bg-teal-500/15 text-teal-700 dark:text-teal-300 text-[10px] font-semibold",
                                                    "{lock_badge}"
                                                }
                                            }
                                            p { class: "text-[11px] font-mono text-muted-foreground break-all",
                                                "Mint: {truncate_mid(&tok.fed_id_hex, 12, 8)} · {tok.notes.len()} note(s)"
                                                if !tok.gateway_url.is_empty() {
                                                    " · {tok.gateway_url}"
                                                }
                                            }
                                            if !tok.memo.trim().is_empty() {
                                                p { class: "text-foreground border-l-2 border-teal-500/50 pl-2",
                                                    "{tok.memo}"
                                                }
                                            }
                                            if !fed_joined {
                                                div { class: "rounded-lg border border-amber-500/40 bg-amber-500/10 p-3 space-y-2",
                                                    div { class: "flex items-start gap-2",
                                                        AlertTriangleIcon { class: "w-4 h-4 text-amber-600 dark:text-amber-400 shrink-0 mt-0.5".to_string() }
                                                        p { class: "text-[11px] text-amber-800 dark:text-amber-200",
                                                            "This token comes from a federation you have not joined yet ({gw_url}). Confirm you trust this mint before joining and claiming."
                                                        }
                                                    }
                                                    label { class: "flex items-center gap-2 text-[11px] font-medium text-foreground cursor-pointer",
                                                        input {
                                                            r#type: "checkbox",
                                                            checked: *rx_trust_unknown.read(),
                                                            onchange: move |e| rx_trust_unknown.set(e.checked()),
                                                        }
                                                        span { "I trust this mint to join and claim this token" }
                                                    }
                                                }
                                            }
                                            if let Some((ref digest_hex, ref rx_pk, lt, ref ref_pk)) = htlc_info {
                                                {
                                                    let clock_status = evaluate_htlc_attested_clock(synced_epoch_ts, lt);
                                                    let claim_clock = evaluate_htlc_claim_clock(synced_epoch_ts, lt);
                                                    let refund_clock = evaluate_htlc_refund_clock(synced_epoch_ts, lt);
                                                    let clock_status_label = match clock_status {
                                                        HtlcClockStatus::NoExpiry => "No expiry".to_string(),
                                                        HtlcClockStatus::Unknown => {
                                                            "Mint clock unknown — sync to check".to_string()
                                                        }
                                                        HtlcClockStatus::Expired => {
                                                            "Expired (refund path open)".to_string()
                                                        }
                                                        HtlcClockStatus::Active { remaining_mins } => {
                                                            format!(
                                                                "Expires in ~{remaining_mins}m (attested mint clock)"
                                                            )
                                                        }
                                                    };
                                                    let rx_refund_btn_label = if *rx_busy.read() {
                                                        "Refunding Expired HTLC…".to_string()
                                                    } else if !fed_joined {
                                                        "Join Mint & Refund HTLC".to_string()
                                                    } else {
                                                        match refund_clock {
                                                            HtlcRefundClockState::Open => {
                                                                "Refund Expired HTLC".to_string()
                                                            }
                                                            HtlcRefundClockState::NeedsClockSync => {
                                                                "Mint clock unknown — sync to check".to_string()
                                                            }
                                                            HtlcRefundClockState::Locked { remaining_mins } => {
                                                                format!("Locked (~{remaining_mins}m)")
                                                            }
                                                            HtlcRefundClockState::NoExpiry => {
                                                                "No expiry".to_string()
                                                            }
                                                        }
                                                    };
                                                    let can_claim = owned_tip_pks
                                                        .iter()
                                                        .any(|p| p.eq_ignore_ascii_case(rx_pk));
                                                    let can_refund = owned_tip_pks
                                                        .iter()
                                                        .any(|p| p.eq_ignore_ascii_case(ref_pk));
                                                    let needs_sync_cta = fed_joined
                                                        && (clock_status == HtlcClockStatus::Unknown
                                                            || (can_refund
                                                                && matches!(
                                                                    refund_clock,
                                                                    HtlcRefundClockState::Locked { .. }
                                                                )));
                                                    rsx! {
                                                        div { class: "rounded-lg border border-teal-500/30 bg-background/70 p-3 space-y-2 text-[11px]",
                                                            div { class: "flex items-center justify-between gap-2 font-mono text-muted-foreground flex-wrap",
                                                                span { "Hashlock: {truncate_mid(digest_hex, 12, 8)}" }
                                                                span { "{clock_status_label}" }
                                                            }
                                                            if needs_sync_cta {
                                                                div { class: "flex items-center justify-between gap-2 rounded-lg border border-amber-500/30 bg-amber-500/10 px-2.5 py-1.5",
                                                                    span { class: "text-[11px] text-amber-800 dark:text-amber-200",
                                                                        if clock_status == HtlcClockStatus::Unknown {
                                                                            "Mint clock unknown — sync to check before claiming or refunding."
                                                                        } else {
                                                                            "Refresh the attested BFT mint clock to check if refund locktime has elapsed."
                                                                        }
                                                                    }
                                                                    button {
                                                                        r#type: "button",
                                                                        disabled: *clock_syncing.read(),
                                                                        class: "inline-flex items-center gap-1 px-2 py-1 rounded-md border border-border bg-background hover:bg-accent text-[11px] font-semibold text-foreground shrink-0 cursor-pointer disabled:opacity-50",
                                                                        onclick: move |_| {
                                                                            clock_syncing.set(true);
                                                                            rx_error.set(None);
                                                                            spawn(async move {
                                                                                if let Err(e) = scruple::sync_all().await {
                                                                                    rx_error.set(Some(e));
                                                                                }
                                                                                clock_syncing.set(false);
                                                                            });
                                                                        },
                                                                        RefreshIcon { class: "w-3 h-3".to_string() }
                                                                        if *clock_syncing.read() { "Syncing…" } else { "Sync Mint Clock" }
                                                                    }
                                                                }
                                                            }
                                                            if can_claim && claim_clock != HtlcClaimClockState::Expired {
                                                                div { class: "space-y-1.5",
                                                                    label { class: "text-foreground font-medium block",
                                                                        "HTLC Preimage (64-hex, leave blank if generated locally)"
                                                                    }
                                                                    input {
                                                                        r#type: "text",
                                                                        class: "w-full px-2.5 py-1.5 rounded-lg border border-border bg-background font-mono text-[11px]",
                                                                        placeholder: "64-hex preimage…",
                                                                        value: "{rx_htlc_preimage.read().as_str()}",
                                                                        oninput: move |e| {
                                                                            rx_htlc_preimage.set(Zeroizing::new(e.value()));
                                                                        },
                                                                    }
                                                                    button {
                                                                        r#type: "button",
                                                                        disabled: *rx_busy.read()
                                                                            || (!fed_joined && !*rx_trust_unknown.read())
                                                                            || (fed_joined && claim_clock == HtlcClaimClockState::NeedsClockSync),
                                                                        class: "w-full py-2 rounded-lg bg-teal-600 hover:bg-teal-700 text-white font-semibold disabled:opacity-50 cursor-pointer",
                                                                        onclick: {
                                                                            let gw = gw_url.clone();
                                                                            let expected_fid = expected_fed_id.clone();
                                                                            move |_| {
                                                                                let raw = rx_input.peek().clone();
                                                                                let pre = rx_htlc_preimage.peek().clone();
                                                                                let need_join = !fed_joined;
                                                                                let gw_c = gw.clone();
                                                                                let fid_c = expected_fid.clone();
                                                                                rx_busy.set(true);
                                                                                rx_error.set(None);
                                                                                spawn(async move {
                                                                                    if need_join
                                                                                        && let Err(e) = scruple::join_federation_pinned(&[gw_c], None, Some(&fid_c)).await
                                                                                    {
                                                                                        rx_error.set(Some(e));
                                                                                        rx_busy.set(false);
                                                                                        return;
                                                                                    }
                                                                                    let pre_opt = (!pre.trim().is_empty()).then_some(pre.as_str());
                                                                                    match scruple::claim_htlc_token(&raw, pre_opt).await {
                                                                                        Ok(note) => {
                                                                                            rx_success.set(Some(note.amount));
                                                                                            rx_input.set(String::new());
                                                                                            if let Ok(mut g) = rx_htlc_preimage.try_write() {
                                                                                                g.zeroize();
                                                                                            }
                                                                                            rx_trust_unknown.set(false);
                                                                                        }
                                                                                        Err(e) => rx_error.set(Some(e)),
                                                                                    }
                                                                                    rx_busy.set(false);
                                                                                });
                                                                            }
                                                                        },
                                                                        if *rx_busy.read() {
                                                                            "Verifying C8 Gates & Claiming HTLC…"
                                                                        } else if fed_joined && claim_clock == HtlcClaimClockState::NeedsClockSync {
                                                                            "Sync Mint Clock to Claim"
                                                                        } else if !fed_joined {
                                                                            "Join Mint & Claim HTLC"
                                                                        } else {
                                                                            "Claim HTLC to Spending"
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                            if can_refund && refund_clock != HtlcRefundClockState::NoExpiry {
                                                                button {
                                                                    r#type: "button",
                                                                    disabled: *rx_busy.read()
                                                                        || (!fed_joined && !*rx_trust_unknown.read())
                                                                        || (fed_joined && refund_clock != HtlcRefundClockState::Open),
                                                                    class: "w-full py-2 rounded-lg border border-amber-500/45 bg-amber-500/10 hover:bg-amber-500/20 text-amber-800 dark:text-amber-200 font-semibold disabled:opacity-50 cursor-pointer",
                                                                    onclick: {
                                                                        let gw = gw_url.clone();
                                                                        let expected_fid = expected_fed_id.clone();
                                                                        move |_| {
                                                                            let raw = rx_input.peek().clone();
                                                                            let need_join = !fed_joined;
                                                                            let gw_c = gw.clone();
                                                                            let fid_c = expected_fid.clone();
                                                                            rx_busy.set(true);
                                                                            rx_error.set(None);
                                                                            spawn(async move {
                                                                                if need_join
                                                                                    && let Err(e) = scruple::join_federation_pinned(&[gw_c], None, Some(&fid_c)).await
                                                                                {
                                                                                    rx_error.set(Some(e));
                                                                                    rx_busy.set(false);
                                                                                    return;
                                                                                }
                                                                                match scruple::refund_htlc_token(&raw).await {
                                                                                    Ok(note) => {
                                                                                        rx_success.set(Some(note.amount));
                                                                                        rx_input.set(String::new());
                                                                                        rx_trust_unknown.set(false);
                                                                                    }
                                                                                    Err(e) => rx_error.set(Some(e)),
                                                                                }
                                                                                rx_busy.set(false);
                                                                            });
                                                                        }
                                                                    },
                                                                    "{rx_refund_btn_label}"
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                            if let Some(ref err) = *rx_error.read() {
                                                p { class: "text-xs text-destructive break-words", "{err}" }
                                            }
                                            if !is_htlc {
                                                button {
                                                    r#type: "button",
                                                    disabled: *rx_busy.read() || (!fed_joined && !*rx_trust_unknown.read()),
                                                    class: "w-full py-2.5 rounded-xl bg-teal-600 hover:bg-teal-700 text-white text-xs font-semibold disabled:opacity-50 transition cursor-pointer",
                                                    onclick: move |_| {
                                                        let raw = rx_input.peek().clone();
                                                        let need_join = !fed_joined;
                                                        let gw = gw_url.clone();
                                                        let fid = expected_fed_id.clone();
                                                        rx_busy.set(true);
                                                        rx_error.set(None);
                                                        spawn(async move {
                                                            if need_join
                                                                && let Err(e) =
                                                                    scruple::join_federation_pinned(&[gw], None, Some(&fid))
                                                                        .await
                                                            {
                                                                rx_error.set(Some(e));
                                                                rx_busy.set(false);
                                                                return;
                                                            }
                                                            match scruple::receive_ecash_token(&raw).await {
                                                                Ok(note) => {
                                                                    rx_success.set(Some(note.amount));
                                                                    rx_input.set(String::new());
                                                                    rx_trust_unknown.set(false);
                                                                }
                                                                Err(e) => rx_error.set(Some(e)),
                                                            }
                                                            rx_busy.set(false);
                                                        });
                                                    },
                                                    if *rx_busy.read() {
                                                        "Proving STARK & Claiming…"
                                                    } else if !fed_joined {
                                                        "Join Mint & Claim to Spending"
                                                    } else {
                                                        "Claim to Spending"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                                Err(err) => rsx! {
                                    p { class: "text-xs text-destructive", "{err}" }
                                },
                            }
                        }
                    }
                },

                SpendingSubTab::Waiting => rsx! {
                    section { class: "rounded-2xl border border-border bg-card p-5 space-y-3",
                        div { class: "flex items-center justify-between gap-2",
                            div { class: "flex items-center gap-2",
                                ClockIcon { class: "w-4 h-4 text-teal-500".to_string() }
                                h2 { class: "text-sm font-semibold text-foreground",
                                    "Outgoing eCash & HTLC Tokens"
                                }
                            }
                            span { class: "text-[11px] text-muted-foreground tabular-nums",
                                "{unclaimed_count} waiting"
                            }
                        }
                        p { class: "text-xs text-muted-foreground",
                            "Re-display QR codes, cancel unclaimed bearer tokens, or refund expired HTLC atomic locks."
                        }
                        if let Some(ref fb) = *waiting_msg.read() {
                            match fb {
                                Ok(ok) => rsx! {
                                    p { class: "text-xs text-emerald-600 dark:text-emerald-400", "{ok}" }
                                },
                                Err(err) => rsx! {
                                    p { class: "text-xs text-destructive break-words", "{err}" }
                                },
                            }
                        }
                        if outgoing_tokens.is_empty() {
                            p { class: "py-6 text-center text-xs text-muted-foreground",
                                "No outgoing bearer tokens created yet."
                            }
                        } else {
                            div { class: "divide-y divide-border/60",
                                for tok in outgoing_tokens.iter() {
                                    {
                                        let tid = tok.id.clone();
                                        let tid_qr = tok.id.clone();
                                        let tid_refund = tok.id.clone();
                                        let tid_dismiss = tok.id.clone();
                                        let amt = tok.amount_grains;
                                        let is_busy = waiting_busy_id.read().as_deref() == Some(tid.as_str());
                                        let action_kind = classify_outgoing_token(tok);
                                        let fed_epoch_ts = feds
                                            .iter()
                                            .find(|f| f.federation_id.eq_ignore_ascii_case(&tok.fed_id))
                                            .map(|f| f.synced_epoch_timestamp)
                                            .filter(|&ts| ts > 0);
                                        let locktime = tok.locktime.unwrap_or(0);
                                        let refund_clock = evaluate_htlc_refund_clock(fed_epoch_ts, locktime);
                                        let refund_status_text = match refund_clock {
                                            HtlcRefundClockState::Open => {
                                                "Expired · Refund path open".to_string()
                                            }
                                            HtlcRefundClockState::NeedsClockSync => {
                                                "Mint clock unknown — sync to check".to_string()
                                            }
                                            HtlcRefundClockState::Locked { remaining_mins } => {
                                                format!("Locked · Refund opens in ~{remaining_mins}m")
                                            }
                                            HtlcRefundClockState::NoExpiry => "No expiry".to_string(),
                                        };
                                        let htlc_btn_label = if is_busy {
                                            "Refunding…".to_string()
                                        } else {
                                            match refund_clock {
                                                HtlcRefundClockState::Open => {
                                                    "Refund Expired HTLC".to_string()
                                                }
                                                HtlcRefundClockState::NeedsClockSync => {
                                                    "Clock Unknown".to_string()
                                                }
                                                HtlcRefundClockState::Locked { remaining_mins } => {
                                                    format!("Locked ({remaining_mins}m)")
                                                }
                                                HtlcRefundClockState::NoExpiry => {
                                                    "No Expiry".to_string()
                                                }
                                            }
                                        };
                                        let p2pk_btn_label = if is_busy {
                                            "Reclaiming…".to_string()
                                        } else {
                                            match refund_clock {
                                                HtlcRefundClockState::Open => {
                                                    "Reclaim Expired P2PK".to_string()
                                                }
                                                HtlcRefundClockState::NeedsClockSync => {
                                                    "Clock Unknown".to_string()
                                                }
                                                HtlcRefundClockState::Locked { remaining_mins } => {
                                                    format!("Locked ({remaining_mins}m)")
                                                }
                                                HtlcRefundClockState::NoExpiry => {
                                                    "No Expiry".to_string()
                                                }
                                            }
                                        };
                                        let (st_label, st_cls) = match tok.status {
                                            OutgoingTokenStatus::Unclaimed => (
                                                "Waiting",
                                                "bg-amber-500/12 text-amber-700 dark:text-amber-300",
                                            ),
                                            OutgoingTokenStatus::Claimed => (
                                                "Claimed",
                                                "bg-emerald-500/12 text-emerald-700 dark:text-emerald-300",
                                            ),
                                            OutgoingTokenStatus::Reclaimed => (
                                                "Reclaimed",
                                                "bg-muted text-muted-foreground",
                                            ),
                                        };
                                        rsx! {
                                            div {
                                                key: "{tid}",
                                                class: "py-3 flex flex-wrap items-center justify-between gap-2 text-xs",
                                                div { class: "min-w-0 space-y-0.5",
                                                    div { class: "flex items-center gap-2 flex-wrap",
                                                        span { class: "font-mono font-semibold text-foreground tabular-nums",
                                                            "{format_scruple_unit(amt, unit)}"
                                                        }
                                                        match action_kind {
                                                            OutgoingTokenActionKind::Htlc => rsx! {
                                                                span { class: "px-2 py-0.5 rounded-full bg-teal-500/12 text-teal-700 dark:text-teal-300 text-[10px] font-semibold",
                                                                    if let Some(alg) = tok.htlc_hash_alg {
                                                                        "HTLC ({alg.short_label()})"
                                                                    } else {
                                                                        "HTLC"
                                                                    }
                                                                }
                                                            },
                                                            OutgoingTokenActionKind::P2pkRefundable
                                                            | OutgoingTokenActionKind::P2pkIrrevocable => rsx! {
                                                                span { class: "px-2 py-0.5 rounded-full bg-sky-500/12 text-sky-700 dark:text-sky-300 text-[10px] font-semibold",
                                                                    "P2PK"
                                                                }
                                                            },
                                                            OutgoingTokenActionKind::Bearer => rsx! {},
                                                        }
                                                        span { class: "px-2 py-0.5 rounded-full text-[10px] font-medium {st_cls}",
                                                            "{st_label}"
                                                        }
                                                        span { class: "text-[10px] text-muted-foreground tabular-nums",
                                                            "{format_relative_time_or(tok.created_at, \"just now\")}"
                                                        }
                                                    }
                                                    if tok.status == OutgoingTokenStatus::Unclaimed
                                                        && matches!(
                                                            action_kind,
                                                            OutgoingTokenActionKind::Htlc
                                                                | OutgoingTokenActionKind::P2pkRefundable
                                                        )
                                                        && locktime > 0
                                                    {
                                                        p { class: "text-[11px] font-mono text-muted-foreground",
                                                            "{refund_status_text}"
                                                            if let Some(ref dig) = tok.htlc_digest_hex {
                                                                " · hash {truncate_mid(dig, 10, 6)}"
                                                            }
                                                        }
                                                    } else if tok.status == OutgoingTokenStatus::Unclaimed
                                                        && action_kind == OutgoingTokenActionKind::P2pkIrrevocable
                                                    {
                                                        p { class: "text-[11px] text-muted-foreground",
                                                            "Locked to recipient SQIsign key (irrevocable)"
                                                        }
                                                    }
                                                    if !tok.memo.trim().is_empty() {
                                                        p { class: "text-[11px] text-muted-foreground truncate", "{tok.memo}" }
                                                    }
                                                }
                                                if tok.status == OutgoingTokenStatus::Unclaimed {
                                                    div { class: "flex items-center gap-1.5 flex-wrap",
                                                        button {
                                                            r#type: "button",
                                                            class: "px-2.5 py-1 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-medium cursor-pointer",
                                                            onclick: move |_| {
                                                                let id = tid_qr.clone();
                                                                spawn(async move {
                                                                    match scruple::get_outgoing_token_secret(&id).await {
                                                                        Ok(secret_tok) => {
                                                                            inspect_token_str.set(Zeroizing::new(secret_tok));
                                                                            inspect_amount.set(amt);
                                                                            inspect_modal_open.set(true);
                                                                        }
                                                                        Err(e) => waiting_msg.set(Some(Err(e))),
                                                                    }
                                                                });
                                                            },
                                                            "QR / Copy"
                                                        }
                                                        match action_kind {
                                                            OutgoingTokenActionKind::Htlc => rsx! {
                                                                if matches!(
                                                                    refund_clock,
                                                                    HtlcRefundClockState::NeedsClockSync
                                                                        | HtlcRefundClockState::Locked { .. }
                                                                ) {
                                                                    button {
                                                                        r#type: "button",
                                                                        disabled: *clock_syncing.read(),
                                                                        class: "inline-flex items-center gap-1 px-2 py-1 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-medium text-foreground cursor-pointer disabled:opacity-50",
                                                                        onclick: move |_| {
                                                                            clock_syncing.set(true);
                                                                            waiting_msg.set(None);
                                                                            spawn(async move {
                                                                                if let Err(e) = scruple::sync_all().await {
                                                                                    waiting_msg.set(Some(Err(e)));
                                                                                }
                                                                                clock_syncing.set(false);
                                                                            });
                                                                        },
                                                                        RefreshIcon { class: "w-3 h-3".to_string() }
                                                                        if *clock_syncing.read() { "Syncing…" } else { "Sync Mint Clock" }
                                                                    }
                                                                }
                                                                button {
                                                                    r#type: "button",
                                                                    disabled: is_busy || refund_clock != HtlcRefundClockState::Open,
                                                                    title: match refund_clock {
                                                                        HtlcRefundClockState::Open => "Refund expired HTLC back to Spending",
                                                                        HtlcRefundClockState::NeedsClockSync => {
                                                                            "Sync attested mint clock before checking refund eligibility"
                                                                        }
                                                                        HtlcRefundClockState::Locked { .. } => {
                                                                            "Refund becomes available after attested mint clock passes locktime"
                                                                        }
                                                                        HtlcRefundClockState::NoExpiry => "No expiry configured",
                                                                    },
                                                                    class: "px-2.5 py-1 rounded-lg bg-amber-600 hover:bg-amber-700 text-white text-[11px] font-semibold disabled:opacity-50 cursor-pointer",
                                                                    onclick: move |_| {
                                                                        let id = tid_refund.clone();
                                                                        waiting_busy_id.set(Some(id.clone()));
                                                                        waiting_msg.set(None);
                                                                        spawn(async move {
                                                                            match scruple::get_outgoing_token_secret(&id).await {
                                                                                Ok(raw_tok) => {
                                                                                    match scruple::refund_htlc_token(&raw_tok).await {
                                                                                        Ok(note) => waiting_msg.set(Some(Ok(format!(
                                                                                            "Refunded expired HTLC ({}) back to Spending!",
                                                                                            format_scruple_unit(note.amount, unit)
                                                                                        )))),
                                                                                        Err(e) => waiting_msg.set(Some(Err(e))),
                                                                                    }
                                                                                }
                                                                                Err(e) => waiting_msg.set(Some(Err(e))),
                                                                            }
                                                                            waiting_busy_id.set(None);
                                                                        });
                                                                    },
                                                                    "{htlc_btn_label}"
                                                                }
                                                            },
                                                            OutgoingTokenActionKind::P2pkRefundable => rsx! {
                                                                if matches!(
                                                                    refund_clock,
                                                                    HtlcRefundClockState::NeedsClockSync
                                                                        | HtlcRefundClockState::Locked { .. }
                                                                ) {
                                                                    button {
                                                                        r#type: "button",
                                                                        disabled: *clock_syncing.read(),
                                                                        class: "inline-flex items-center gap-1 px-2 py-1 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-medium text-foreground cursor-pointer disabled:opacity-50",
                                                                        onclick: move |_| {
                                                                            clock_syncing.set(true);
                                                                            waiting_msg.set(None);
                                                                            spawn(async move {
                                                                                if let Err(e) = scruple::sync_all().await {
                                                                                    waiting_msg.set(Some(Err(e)));
                                                                                }
                                                                                clock_syncing.set(false);
                                                                            });
                                                                        },
                                                                        RefreshIcon { class: "w-3 h-3".to_string() }
                                                                        if *clock_syncing.read() { "Syncing…" } else { "Sync Mint Clock" }
                                                                    }
                                                                }
                                                                button {
                                                                    r#type: "button",
                                                                    disabled: is_busy || refund_clock != HtlcRefundClockState::Open,
                                                                    class: "px-2.5 py-1 rounded-lg bg-amber-600 hover:bg-amber-700 text-white text-[11px] font-semibold disabled:opacity-50 cursor-pointer",
                                                                    onclick: move |_| {
                                                                        let id = tid_refund.clone();
                                                                        waiting_busy_id.set(Some(id.clone()));
                                                                        waiting_msg.set(None);
                                                                        spawn(async move {
                                                                            match scruple::get_outgoing_token_secret(&id).await {
                                                                                Ok(raw_tok) => {
                                                                                    match scruple::reclaim_expired_p2pk_token(&raw_tok).await {
                                                                                        Ok(note) => waiting_msg.set(Some(Ok(format!(
                                                                                            "Reclaimed expired P2PK token ({}) back to Spending!",
                                                                                            format_scruple_unit(note.amount, unit)
                                                                                        )))),
                                                                                        Err(e) => waiting_msg.set(Some(Err(e))),
                                                                                    }
                                                                                }
                                                                                Err(e) => waiting_msg.set(Some(Err(e))),
                                                                            }
                                                                            waiting_busy_id.set(None);
                                                                        });
                                                                    },
                                                                    "{p2pk_btn_label}"
                                                                }
                                                            },
                                                            OutgoingTokenActionKind::P2pkIrrevocable => rsx! {
                                                                span { class: "px-2 py-1 rounded-lg bg-muted text-muted-foreground text-[11px] font-medium",
                                                                    "Awaiting recipient"
                                                                }
                                                            },
                                                            OutgoingTokenActionKind::Bearer => rsx! {
                                                                button {
                                                                    r#type: "button",
                                                                    disabled: is_busy,
                                                                    class: "px-2.5 py-1 rounded-lg bg-primary text-primary-foreground text-[11px] font-semibold hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                                                                    onclick: move |_| {
                                                                        let id = tid.clone();
                                                                        waiting_busy_id.set(Some(id.clone()));
                                                                        waiting_msg.set(None);
                                                                        spawn(async move {
                                                                            match scruple::reclaim_outgoing_token(&id).await {
                                                                                Ok(note) => waiting_msg.set(Some(Ok(format!(
                                                                                    "Reclaimed {} back to Spending!",
                                                                                    format_scruple_unit(note.amount, unit)
                                                                                )))),
                                                                                Err(e) => waiting_msg.set(Some(Err(e))),
                                                                            }
                                                                            waiting_busy_id.set(None);
                                                                        });
                                                                    },
                                                                    if is_busy { "Reclaiming…" } else { "Cancel & Reclaim" }
                                                                }
                                                            },
                                                        }
                                                    }
                                                } else {
                                                    button {
                                                        r#type: "button",
                                                        disabled: is_busy,
                                                        class: "px-2.5 py-1 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-medium text-muted-foreground hover:text-foreground disabled:opacity-50 cursor-pointer",
                                                        onclick: move |_| {
                                                            let id = tid_dismiss.clone();
                                                            waiting_busy_id.set(Some(id.clone()));
                                                            waiting_msg.set(None);
                                                            spawn(async move {
                                                                match scruple::dismiss_outgoing_token(&id).await {
                                                                    Ok(true) => waiting_msg.set(Some(Ok(
                                                                        "Dismissed settled outgoing token.".to_string(),
                                                                    ))),
                                                                    Ok(false) => {}
                                                                    Err(e) => waiting_msg.set(Some(Err(e))),
                                                                }
                                                                waiting_busy_id.set(None);
                                                            });
                                                        },
                                                        if is_busy { "Dismissing…" } else { "Dismiss" }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                },
            }

            // On-Demand Outgoing Token QR/Copy Modal (bearer secrets stay out of GlobalStore)
            Modal {
                open: inspect_modal_open,
                title: Some("Share Bearer eCash Token".to_string()),
                size: ModalSize::Md,
                on_close: move |_| {
                    inspect_modal_open.set(false);
                    if let Ok(mut g) = inspect_token_str.try_write() {
                        g.zeroize();
                    }
                },
                ModalBody {
                    div { class: "space-y-4 text-center",
                        p { class: "text-sm font-mono font-bold text-foreground tabular-nums",
                            "{format_scruple_unit(*inspect_amount.read(), unit)}"
                        }
                        if !inspect_token_str.read().is_empty() {
                            div { class: "flex justify-center",
                                div { class: "p-3 rounded-2xl bg-white border border-border",
                                    QrCodeSvg {
                                        value: inspect_token_str.read().as_str().to_string(),
                                        label: Some("Outgoing Scruple eCash QR".to_string()),
                                        class: Some("w-48 h-48".to_string()),
                                    }
                                }
                            }
                            div { class: "p-2.5 rounded-xl bg-muted/40 border border-border font-mono text-[11px] break-all text-left max-h-24 overflow-y-auto select-all",
                                "{inspect_token_str.read().as_str()}"
                            }
                            CopyButton {
                                value: inspect_token_str.read().as_str().to_string(),
                                label: Some("Copy Token".to_string()),
                                icon: true,
                            }
                        }
                    }
                }
            }

            if *htlc_invoice_modal_open.read() {
                HtlcInvoiceModal {
                    on_close: move |_| htlc_invoice_modal_open.set(false),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostrblue_protocol::scruple_types::HtlcHashAlgorithm;

    #[test]
    fn p1_29_p2_30_htlc_clock_never_falls_back_to_local_time_and_splits_claim_vs_refund() {
        // Missing or zero attested BFT epoch timestamp MUST report Unknown / NeedsClockSync.
        assert_eq!(evaluate_htlc_attested_clock(None, 2_000_000_000), HtlcClockStatus::Unknown);
        assert_eq!(evaluate_htlc_attested_clock(Some(0), 2_000_000_000), HtlcClockStatus::Unknown);
        assert_eq!(
            evaluate_htlc_claim_clock(None, 2_000_000_000),
            HtlcClaimClockState::NeedsClockSync
        );
        assert_eq!(
            evaluate_htlc_refund_clock(None, 2_000_000_000),
            HtlcRefundClockState::NeedsClockSync
        );

        // Before locktime: Claim is Open, Refund is Locked.
        assert_eq!(
            evaluate_htlc_claim_clock(Some(1_999_999_400), 2_000_000_000),
            HtlcClaimClockState::Open
        );
        assert_eq!(
            evaluate_htlc_refund_clock(Some(1_999_999_400), 2_000_000_000),
            HtlcRefundClockState::Locked { remaining_mins: 10 }
        );

        // At/after locktime: Claim is Expired, Refund is Open.
        assert_eq!(
            evaluate_htlc_claim_clock(Some(2_000_000_000), 2_000_000_000),
            HtlcClaimClockState::Expired
        );
        assert_eq!(
            evaluate_htlc_refund_clock(Some(2_000_000_000), 2_000_000_000),
            HtlcRefundClockState::Open
        );

        // No expiry (`locktime == 0`).
        assert_eq!(evaluate_htlc_claim_clock(None, 0), HtlcClaimClockState::Open);
        assert_eq!(
            evaluate_htlc_refund_clock(None, 0),
            HtlcRefundClockState::NoExpiry
        );
    }

    #[test]
    fn p0_12_classifies_outgoing_bearer_htlc_and_p2pk_tokens_distinctly() {
        let base = OutgoingTokenSummary {
            id: "t1".into(),
            fed_id: "aa".repeat(32),
            amount_grains: 10_000,
            fee_grains: 1,
            memo: String::new(),
            created_at: 1_796_500_000,
            status: OutgoingTokenStatus::Unclaimed,
            has_lock_descriptor: false,
            htlc_hash_alg: None,
            locktime: None,
            htlc_digest_hex: None,
        };
        assert_eq!(classify_outgoing_token(&base), OutgoingTokenActionKind::Bearer);

        let htlc = OutgoingTokenSummary {
            has_lock_descriptor: true,
            htlc_hash_alg: Some(HtlcHashAlgorithm::Sha256),
            locktime: Some(1_796_600_000),
            htlc_digest_hex: Some("bb".repeat(32)),
            ..base.clone()
        };
        assert_eq!(classify_outgoing_token(&htlc), OutgoingTokenActionKind::Htlc);

        let p2pk_ref = OutgoingTokenSummary {
            has_lock_descriptor: true,
            locktime: Some(1_796_600_000),
            ..base.clone()
        };
        assert_eq!(
            classify_outgoing_token(&p2pk_ref),
            OutgoingTokenActionKind::P2pkRefundable
        );

        let p2pk_irrev = OutgoingTokenSummary {
            has_lock_descriptor: true,
            locktime: None,
            ..base
        };
        assert_eq!(
            classify_outgoing_token(&p2pk_irrev),
            OutgoingTokenActionKind::P2pkIrrevocable
        );
    }
}
