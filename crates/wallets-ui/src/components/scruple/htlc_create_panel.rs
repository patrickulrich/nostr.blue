//! Outgoing SIP-0002 HTLC Atomic Lock composer rendered inside [`super::ScrupleSpendingTab`]
//! when the Send mode toggle is switched to `HTLC Atomic Lock`.
//!
//! Enforces:
//! - SHA-256 (`0x03`) strictly gated on federation `supported_lock_tags.contains(&0x03)`.
//! - Locktime strictly anchored to the federation's ML-DSA-65 attested `synced_epoch_timestamp`
//!   plus a bounded `locktime_offset_secs` (`300s..=30d`).
//! - Displays the created `scashA...` HTLC note QR + Copy + Outbox expiry tracking details.

use dioxus::core::use_drop;
use dioxus::prelude::*;
use nostrblue_protocol::scruple_tips::format_grains_exact;
use nostrblue_protocol::scruple_types::{
    HtlcHashAlgorithm, LOCK_TAG_HTLC, LOCK_TAG_HTLC_SHA256, MAX_HTLC_LOCKTIME_OFFSET_SECS,
    MAX_MEMO_LEN, MIN_HTLC_LOCKTIME_MARGIN_SECS, PK_LEN,
};
use zeroize::{Zeroize, Zeroizing};

use super::{
    federation_display_name, format_scruple_unit, parse_scruple_input_to_grains, truncate_mid,
};
use crate::components::copy_button::CopyButton;
use crate::components::icons::{AlertTriangleIcon, CheckCircleIcon, ClockIcon, LockIcon};
use crate::components::QrCodeSvg;
use crate::stores::scruple::{self, ScrupleDisplayUnit, ScrupleWalletStoreStoreExt, SCRUPLE_WALLET};

#[derive(Clone, Debug)]
struct CreatedHtlcView {
    token: Zeroizing<String>,
    amount_grains: u64,
    fee_grains: u64,
    htlc_digest_hex: String,
    hash_alg: HtlcHashAlgorithm,
    locktime: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExpiryPreset {
    Min15,
    Hour1,
    Hour6,
    Hour24,
    Custom,
}

impl ExpiryPreset {
    fn secs(self) -> Option<u64> {
        match self {
            Self::Min15 => Some(15 * 60),
            Self::Hour1 => Some(3600),
            Self::Hour6 => Some(6 * 3600),
            Self::Hour24 => Some(24 * 3600),
            Self::Custom => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Min15 => "15m",
            Self::Hour1 => "1h",
            Self::Hour6 => "6h",
            Self::Hour24 => "24h",
            Self::Custom => "Custom",
        }
    }
}

#[component]
pub fn HtlcCreatePanel() -> Element {
    let store = SCRUPLE_WALLET.resolve();
    let unit = store.prefs().read().display_unit;
    let in_xsl = unit == ScrupleDisplayUnit::Xsl;
    let feds = store.federations().read().clone();

    let mut selected_fed = use_signal(String::new);
    let mut hash_alg = use_signal(|| HtlcHashAlgorithm::Blake3);
    let mut amount_input = use_signal(String::new);
    let mut receiver_pk_input = use_signal(String::new);
    let mut digest_input = use_signal(String::new);
    let mut memo_input = use_signal(String::new);
    let mut expiry_preset = use_signal(|| ExpiryPreset::Hour1);
    let mut custom_mins = use_signal(|| "60".to_string());
    let mut busy = use_signal(|| false);
    let mut error = use_signal(|| Option::<String>::None);
    let mut created = use_signal(|| Option::<CreatedHtlcView>::None);

    use_drop(move || {
        if let Ok(mut g) = created.try_write() {
            if let Some(ref mut v) = *g {
                v.token.zeroize();
            }
            *g = None;
        }
    });

    let active_fed = {
        let sel = selected_fed.read().clone();
        if !sel.is_empty() {
            feds.iter().find(|f| f.federation_id == sel).cloned()
        } else {
            feds.iter().max_by_key(|f| f.unspent_grains).cloned()
        }
    };

    let supports_blake3 = active_fed
        .as_ref()
        .is_some_and(|f| f.supported_lock_tags.is_empty() || f.supported_lock_tags.contains(&LOCK_TAG_HTLC));
    let supports_sha256 = active_fed
        .as_ref()
        .is_some_and(|f| f.supported_lock_tags.contains(&LOCK_TAG_HTLC_SHA256));
    let has_preimage_disclosure = active_fed
        .as_ref()
        .is_some_and(|f| f.htlc_preimage_disclosure);
    let synced_epoch_ts = active_fed
        .as_ref()
        .map(|f| f.synced_epoch_timestamp)
        .unwrap_or(0);

    let effective_hash_alg = if *hash_alg.read() == HtlcHashAlgorithm::Sha256 && !supports_sha256 {
        HtlcHashAlgorithm::Blake3
    } else {
        *hash_alg.read()
    };

    let offset_secs: Option<u64> = match *expiry_preset.read() {
        ExpiryPreset::Custom => custom_mins
            .read()
            .trim()
            .parse::<u64>()
            .ok()
            .map(|m| m.saturating_mul(60)),
        preset => preset.secs(),
    };
    let offset_valid = offset_secs.is_some_and(|s| {
        (MIN_HTLC_LOCKTIME_MARGIN_SECS..=MAX_HTLC_LOCKTIME_OFFSET_SECS).contains(&s)
    });

    let memo_bytes = memo_input.read().len();
    let memo_too_long = memo_bytes > MAX_MEMO_LEN;

    if let Some(ref view) = *created.read() {
        let tok = view.token.as_str().to_string();
        return rsx! {
            div { class: "space-y-4 text-center",
                div { class: "inline-flex items-center gap-1.5 px-3 py-1 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 text-xs font-semibold",
                    CheckCircleIcon { class: "w-4 h-4".to_string() }
                    "HTLC ({view.hash_alg.short_label()}) Ready · {format_scruple_unit(view.amount_grains, unit)}"
                }
                p { class: "text-xs text-muted-foreground leading-relaxed",
                    "Tracked in Waiting/Outbox. Recipient claims before locktime by revealing the preimage; if unclaimed after expiry, click Refund Expired HTLC in Waiting. Fee: {format_grains_exact(view.fee_grains)}."
                }
                div { class: "rounded-xl border border-border bg-muted/30 p-2.5 text-[11px] font-mono text-muted-foreground flex flex-wrap items-center justify-between gap-2",
                    span { "Digest: {truncate_mid(&view.htlc_digest_hex, 12, 8)}" }
                    span { "Locktime Unix: {view.locktime}" }
                }
                div { class: "flex justify-center",
                    div { class: "p-3 rounded-2xl bg-white border border-border shadow-xs",
                        QrCodeSvg {
                            value: tok.clone(),
                            label: Some("Scruple HTLC-locked eCash QR".to_string()),
                            class: Some("w-52 h-52".to_string()),
                        }
                    }
                }
                div { class: "p-2.5 rounded-xl bg-muted/40 border border-border font-mono text-[11px] break-all text-left max-h-24 overflow-y-auto select-all",
                    "{tok}"
                }
                div { class: "flex flex-wrap items-center justify-center gap-2",
                    CopyButton {
                        value: tok,
                        label: Some("Copy HTLC Token".to_string()),
                        class: Some("inline-flex items-center gap-1.5 px-4 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 transition cursor-pointer".to_string()),
                        copied_class: Some("inline-flex items-center gap-1.5 px-4 py-2 rounded-xl bg-emerald-600 text-white text-xs font-semibold transition".to_string()),
                        icon: true,
                    }
                    button {
                        r#type: "button",
                        class: "px-3.5 py-2 rounded-xl text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                        onclick: move |_| {
                            if let Ok(mut g) = created.try_write() {
                                if let Some(ref mut v) = *g {
                                    v.token.zeroize();
                                }
                                *g = None;
                            }
                            error.set(None);
                        },
                        "Create Another HTLC"
                    }
                }
            }
        };
    }

    rsx! {
        div { class: "space-y-4 text-xs",
            div { class: "flex items-center justify-between gap-2 flex-wrap",
                div { class: "flex items-center gap-2",
                    LockIcon { class: "w-4 h-4 text-teal-500".to_string() }
                    h2 { class: "text-sm font-semibold text-foreground",
                        "Create HTLC Atomic Lock Note"
                    }
                }
                if active_fed.is_some() {
                    div { class: "flex flex-wrap items-center gap-1 text-[10px]",
                        span {
                            class: if supports_blake3 {
                                "px-2 py-0.5 rounded-full bg-teal-500/12 text-teal-700 dark:text-teal-300 font-semibold"
                            } else {
                                "px-2 py-0.5 rounded-full bg-muted text-muted-foreground"
                            },
                            "0x02 BLAKE3"
                        }
                        span {
                            class: if supports_sha256 {
                                "px-2 py-0.5 rounded-full bg-teal-500/12 text-teal-700 dark:text-teal-300 font-semibold"
                            } else {
                                "px-2 py-0.5 rounded-full bg-muted text-muted-foreground line-through"
                            },
                            "0x03 SHA-256"
                        }
                        if has_preimage_disclosure {
                            span { class: "px-2 py-0.5 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 font-semibold",
                                "Preimage Disclosure"
                            }
                        }
                    }
                }
            }

            if feds.is_empty() {
                div { class: "rounded-xl border border-border bg-muted/30 p-4 text-muted-foreground",
                    "No Scruple mint joined yet. Open Settings to join a federation."
                }
            } else {
                if feds.len() > 1 {
                    div { class: "space-y-1",
                        label { class: "font-medium text-foreground block", "From Mint" }
                        select {
                            class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground",
                            value: "{selected_fed.read()}",
                            onchange: move |evt| {
                                selected_fed.set(evt.value());
                                error.set(None);
                            },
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
                    div { class: "flex items-center justify-between text-muted-foreground",
                        span { "Mint: {federation_display_name(fed)}" }
                        span { class: "font-mono tabular-nums",
                            "Available: {format_scruple_unit(fed.unspent_grains, unit)}"
                        }
                    }
                }

                // Hash algorithm selector (0x03 SHA-256 strictly gated on federation capability)
                div { class: "space-y-1.5",
                    label { class: "font-medium text-foreground block", "Hash Algorithm" }
                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2",
                        button {
                            r#type: "button",
                            class: if effective_hash_alg == HtlcHashAlgorithm::Blake3 {
                                "px-3 py-2 rounded-xl border border-teal-500/50 bg-teal-500/12 text-teal-800 dark:text-teal-200 font-semibold text-left cursor-pointer"
                            } else {
                                "px-3 py-2 rounded-xl border border-border bg-background hover:bg-accent text-foreground font-medium text-left cursor-pointer"
                            },
                            onclick: move |_| {
                                hash_alg.set(HtlcHashAlgorithm::Blake3);
                                error.set(None);
                            },
                            div { "BLAKE3 (0x02)" }
                            div { class: "text-[10px] text-muted-foreground font-normal",
                                "Native SIP-0002 atomic swaps"
                            }
                        }
                        button {
                            r#type: "button",
                            disabled: !supports_sha256,
                            title: if supports_sha256 {
                                "Lightning-compatible SHA-256 HTLC (0x03)"
                            } else {
                                "Selected federation does not advertise 0x03 SHA-256 HTLC support"
                            },
                            class: if effective_hash_alg == HtlcHashAlgorithm::Sha256 {
                                "px-3 py-2 rounded-xl border border-teal-500/50 bg-teal-500/12 text-teal-800 dark:text-teal-200 font-semibold text-left cursor-pointer"
                            } else {
                                "px-3 py-2 rounded-xl border border-border bg-background hover:bg-accent text-foreground font-medium text-left disabled:opacity-45 disabled:cursor-not-allowed cursor-pointer"
                            },
                            onclick: move |_| {
                                if supports_sha256 {
                                    hash_alg.set(HtlcHashAlgorithm::Sha256);
                                    error.set(None);
                                }
                            },
                            div { "SHA-256 (0x03)" }
                            div { class: "text-[10px] text-muted-foreground font-normal",
                                if supports_sha256 {
                                    "Lightning / cross-chain BOLT-11 payment_hash"
                                } else {
                                    "Not advertised by selected mint"
                                }
                            }
                        }
                    }
                }

                // Amount
                div { class: "space-y-1",
                    label { class: "font-medium text-foreground block",
                        if in_xsl { "Amount (XSL)" } else { "Amount (grains)" }
                    }
                    input {
                        r#type: "text",
                        class: "w-full px-3.5 py-2.5 rounded-xl border border-border bg-background text-base font-mono text-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                        placeholder: if in_xsl { "0.10" } else { "50000" },
                        value: "{amount_input.read()}",
                        oninput: move |evt| {
                            amount_input.set(evt.value());
                            error.set(None);
                        },
                    }
                }

                // Recipient SQIsign pubkey (83 bytes = 166 hex)
                div { class: "space-y-1",
                    div { class: "flex items-center justify-between gap-2",
                        label { class: "font-medium text-foreground",
                            "Recipient SQIsign Public Key ({PK_LEN * 2}-hex)"
                        }
                        span { class: "text-[10px] font-mono text-muted-foreground tabular-nums",
                            "{receiver_pk_input.read().trim().len()}/{PK_LEN * 2}"
                        }
                    }
                    input {
                        r#type: "text",
                        class: "w-full px-3 py-2 rounded-xl border border-border bg-background font-mono text-[11px] text-foreground",
                        placeholder: "166-char lowercase hex SQIsign receiving key…",
                        value: "{receiver_pk_input.read()}",
                        oninput: move |evt| {
                            receiver_pk_input.set(evt.value());
                            error.set(None);
                        },
                    }
                }

                // Payment hash digest (32 bytes = 64 hex)
                div { class: "space-y-1",
                    div { class: "flex items-center justify-between gap-2",
                        label { class: "font-medium text-foreground",
                            "Payment Hash Digest ({effective_hash_alg.short_label()}, 64-hex)"
                        }
                        span { class: "text-[10px] font-mono text-muted-foreground tabular-nums",
                            "{digest_input.read().trim().len()}/64"
                        }
                    }
                    input {
                        r#type: "text",
                        class: "w-full px-3 py-2 rounded-xl border border-border bg-background font-mono text-[11px] text-foreground",
                        placeholder: "64-char hex payment hash…",
                        value: "{digest_input.read()}",
                        oninput: move |evt| {
                            digest_input.set(evt.value());
                            error.set(None);
                        },
                    }
                }

                // Expiry preset pills + attested epoch preview
                div { class: "space-y-2",
                    div { class: "flex items-center justify-between gap-2",
                        label { class: "font-medium text-foreground inline-flex items-center gap-1",
                            ClockIcon { class: "w-3.5 h-3.5 text-teal-500".to_string() }
                            "Refund Locktime (Anchored to Attested Mint Epoch)"
                        }
                    }
                    div { class: "flex flex-wrap items-center gap-1.5",
                        for preset in [
                            ExpiryPreset::Min15,
                            ExpiryPreset::Hour1,
                            ExpiryPreset::Hour6,
                            ExpiryPreset::Hour24,
                            ExpiryPreset::Custom,
                        ] {
                            {
                                let active = *expiry_preset.read() == preset;
                                rsx! {
                                    button {
                                        key: "{preset.label()}",
                                        r#type: "button",
                                        class: if active {
                                            "px-3 py-1.5 rounded-lg bg-teal-600 text-white font-semibold cursor-pointer"
                                        } else {
                                            "px-3 py-1.5 rounded-lg border border-border bg-background hover:bg-accent text-foreground font-medium cursor-pointer"
                                        },
                                        onclick: move |_| {
                                            expiry_preset.set(preset);
                                            error.set(None);
                                        },
                                        "{preset.label()}"
                                    }
                                }
                            }
                        }
                    }
                    if *expiry_preset.read() == ExpiryPreset::Custom {
                        div { class: "flex items-center gap-2",
                            input {
                                r#type: "text",
                                class: "w-32 px-3 py-1.5 rounded-xl border border-border bg-background font-mono text-xs text-foreground",
                                placeholder: "Minutes (5–43200)",
                                value: "{custom_mins.read()}",
                                oninput: move |evt| {
                                    custom_mins.set(evt.value());
                                    error.set(None);
                                },
                            }
                            span { class: "text-[11px] text-muted-foreground",
                                "minutes (min 5m / max 30d)"
                            }
                        }
                    }
                    if synced_epoch_ts == 0 {
                        div { class: "rounded-lg border border-amber-500/40 bg-amber-500/10 p-2.5 flex items-start gap-2 text-[11px] text-amber-800 dark:text-amber-200",
                            AlertTriangleIcon { class: "w-3.5 h-3.5 shrink-0 mt-0.5".to_string() }
                            span { "Mint consensus epoch timestamp has not synced yet. Click Sync before locking an HTLC." }
                        }
                    } else if let Some(off) = offset_secs {
                        p { class: "text-[11px] text-muted-foreground font-mono tabular-nums",
                            if offset_valid {
                                "Attested locktime: {synced_epoch_ts.saturating_add(off)} (epoch {synced_epoch_ts} + {off}s) · Recipient claims < locktime; you refund ≥ locktime."
                            } else {
                                "Locktime offset must be between {MIN_HTLC_LOCKTIME_MARGIN_SECS}s (5m) and {MAX_HTLC_LOCKTIME_OFFSET_SECS}s (30d)."
                            }
                        }
                    }
                }

                // Memo
                div { class: "space-y-1",
                    div { class: "flex items-center justify-between gap-2",
                        label { class: "font-medium text-foreground", "Memo (optional)" }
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
                        class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground",
                        placeholder: "Atomic swap reference…",
                        value: "{memo_input.read()}",
                        oninput: move |evt| {
                            memo_input.set(evt.value());
                            error.set(None);
                        },
                    }
                }

                if let Some(ref err) = *error.read() {
                    p { class: "text-destructive break-words", "{err}" }
                }

                button {
                    r#type: "button",
                    disabled: *busy.read() || memo_too_long || !offset_valid || synced_epoch_ts == 0,
                    class: "w-full py-2.5 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 disabled:opacity-50 transition cursor-pointer",
                    onclick: move |_| {
                        let raw_amt = amount_input.peek().clone();
                        let fed = selected_fed.peek().clone();
                        let rx_pk = receiver_pk_input.peek().trim().to_string();
                        let digest = digest_input.peek().trim().to_string();
                        let memo = memo_input.peek().clone();
                        let alg = effective_hash_alg;
                        let Some(off) = offset_secs else {
                            error.set(Some("Enter a valid locktime duration".to_string()));
                            return;
                        };
                        let grains = match parse_scruple_input_to_grains(&raw_amt, in_xsl) {
                            Ok(g) => g,
                            Err(e) => {
                                error.set(Some(e));
                                return;
                            }
                        };
                        if rx_pk.len() != PK_LEN * 2 {
                            error.set(Some(format!(
                                "Recipient SQIsign public key must be {} hex characters",
                                PK_LEN * 2
                            )));
                            return;
                        }
                        if digest.len() != 64 {
                            error.set(Some(
                                "Payment hash digest must be 64 hex characters (32 bytes)"
                                    .to_string(),
                            ));
                            return;
                        }
                        busy.set(true);
                        error.set(None);
                        spawn(async move {
                            let fed_opt = (!fed.is_empty()).then_some(fed.as_str());
                            match scruple::create_htlc_note(
                                fed_opt,
                                grains,
                                &rx_pk,
                                &digest,
                                alg,
                                off,
                                &memo,
                            )
                            .await
                            {
                                Ok(res) => {
                                    created.set(Some(CreatedHtlcView {
                                        token: Zeroizing::new(res.token),
                                        amount_grains: res.amount_grains,
                                        fee_grains: res.fee_grains,
                                        htlc_digest_hex: res.htlc_digest_hex,
                                        hash_alg: res.hash_alg,
                                        locktime: res.locktime,
                                    }));
                                    amount_input.set(String::new());
                                    digest_input.set(String::new());
                                    memo_input.set(String::new());
                                }
                                Err(e) => error.set(Some(e)),
                            }
                            busy.set(false);
                        });
                    },
                    if *busy.read() {
                        "Proving STARK & Locking HTLC…"
                    } else {
                        "Create HTLC-Locked Note"
                    }
                }
            }
        }
    }
}
