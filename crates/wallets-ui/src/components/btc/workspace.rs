//! Embeddable Dual On-Chain Bitcoin (BTC L1) wallet workspace mounted inside
//! `/wallet?asset=btc&wallet=onchain`.
//!
//! Features:
//! - Explicit opt-in Terms & Esplora Anti-Correlation gate (`settings.payments.accept_btc_onchain_terms`)
//! - Top segmented switcher: `Funding Key · SegWit` (DEFAULT, BIP-84 `bc1q…`) | `NIP-BC · Nostr Key` (BIP-341 `bc1p…`)
//! - Non-intrusive 1-click NIP-BC Zap → Funding Key SegWit sweep banner & action
//! - Receive panel with QR, Copy, BIP-84 derivation badge, spent-address reuse warning,
//!   address rotation, and explicit static-address NIP-A3 `kind:10133` warning modal
//! - Send panel accepting mainnet addresses, BIP-352 Silent Payments (`sp1…`), and BIP-321
//!   `bitcoin:` URIs, with Slow/Normal/Fast/Custom fee selector, RBF toggle, Watch-Only PSBT
//!   export/broadcast, and mandatory Pre-Send Review Modal with `FEE_ABOVE_PREVIEW` protection
//! - UTXO Coin Control (freeze/unfreeze, custom label, lock & confirmation badges)
//! - Activity list with direction, fee, confirmation, ambiguous-broadcast warning, and RBF Bump Fee

#[cfg(feature = "cashu")]
use base64::Engine as _;
use dioxus::prelude::*;
use nostrblue_core::stores::ui::settings_store::{
    AppSettingsStoreExt, OnchainBtcWalletMode, SETTINGS,
};
use nostrblue_protocol::nip99_commerce::format_sats_exact;
#[cfg(feature = "cashu")]
use nostrblue_ui::use_stale_guard;

use crate::components::icons::{
    AlertTriangleIcon, ArrowsExchangeIcon, BitcoinIcon, CheckCircleIcon, ClockIcon, DownloadIcon,
    KeyIcon, LockIcon, RefreshIcon, SendIcon, SettingsIcon, ShieldIcon, TagIcon, UploadIcon,
    ZapIcon,
};
#[cfg(feature = "external_payment_uris")]
use crate::components::icons::ExternalLinkIcon;
use crate::components::modal::ModalSize;
use crate::components::wallet_shared::{
    format_btc_fiat_reactive, format_relative_timestamp, is_balance_hidden, truncate_middle,
    AmountAsset, WalletAmountInput,
};
use crate::components::{CopyButton, Modal, QrCodeSvg, QrScanner};
use crate::stores::btc::{
    self, BtcOnChainStoreStateStoreExt, BtcTxView, BtcUtxoView, WireSendPlanPreview,
    BTC_ONCHAIN_WALLET, CAP_EXTERNAL_NIP55, CAP_LOCAL_KEY,
};
use crate::stores::ui::i18n::tr;
use crate::stores::{auth_store, onboarding};

/// External prefill action delivered from `/wallet` universal QR scanner or quick-send.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BtcOnChainPrefillAction {
    Send {
        target: String,
        amount_sats: Option<u64>,
    },
    Receive,
    SweepNipBc,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum BtcWorkspaceTab {
    #[default]
    Receive,
    Send,
    Utxos,
    Activity,
}

impl BtcWorkspaceTab {
    fn from_param(tab: Option<&str>) -> Self {
        match tab.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("send") | Some("pay") | Some("psbt") => Self::Send,
            Some("utxos") | Some("coins") => Self::Utxos,
            Some("activity") | Some("history") => Self::Activity,
            _ => Self::Receive,
        }
    }

    fn as_param(self) -> Option<String> {
        match self {
            Self::Receive => None,
            Self::Send => Some("send".to_string()),
            Self::Utxos => Some("utxos".to_string()),
            Self::Activity => Some("activity".to_string()),
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Receive => "Receive",
            Self::Send => "Send",
            Self::Utxos => "UTXOs",
            Self::Activity => "Activity",
        }
    }

    fn display_label(self) -> String {
        match self {
            Self::Receive => tr("wallets.receive"),
            Self::Send => tr("wallets.send"),
            Self::Utxos => "UTXOs".to_string(),
            Self::Activity => tr("wallets.activity"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum FeeTierSelection {
    Slow,
    #[default]
    Normal,
    Fast,
    Custom,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PsbtExportFormat {
    #[default]
    Base64,
    Hex,
    #[cfg(feature = "cashu")]
    UrQr,
}

/// Convert either Base64, Hex, or single/multi-part `ur:crypto-psbt/…` text into
/// a clean PSBT payload suitable for `btc::import_and_broadcast_signed_psbt`.
fn normalize_signed_psbt_input(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Paste a signed BIP-174 PSBT (Base64, Hex, or ur:crypto-psbt/…) first.".to_string());
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("ur:crypto-psbt/") {
        #[cfg(feature = "cashu")]
        {
            let mut decoder = nostrblue_protocol::nips::cashu_ur::PsbtUrDecoder::default();
            let mut count = 0usize;
            for token in trimmed.split_whitespace() {
                if token.to_ascii_lowercase().starts_with("ur:crypto-psbt/") {
                    decoder.receive(token)?;
                    count += 1;
                    if decoder.complete() {
                        break;
                    }
                }
            }
            if count == 0 {
                return Err("No valid ur:crypto-psbt/… frames found.".to_string());
            }
            if !decoder.complete() {
                let resolved = decoder.resolved_fragment_count().unwrap_or(0);
                let total = decoder.fragment_count();
                return Err(format!(
                    "Incomplete ur:crypto-psbt sequence ({resolved}/{total} frames received). Paste or scan the remaining frames."
                ));
            }
            let bytes = decoder
                .psbt_bytes()?
                .ok_or_else(|| "UR crypto-psbt decoder returned empty payload.".to_string())?;
            return Ok(base64::engine::general_purpose::STANDARD.encode(&bytes));
        }
        #[cfg(not(feature = "cashu"))]
        {
            return Err("BC-UR ur:crypto-psbt decoding is not enabled in this build; paste Base64 or Hex.".to_string());
        }
    }
    Ok(trimmed.to_string())
}

#[cfg(feature = "cashu")]
fn encode_psbt_b64_to_ur_frames(psbt_b64: &str) -> Result<Vec<String>, String> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(psbt_b64.trim())
        .map_err(|e| format!("Invalid PSBT base64: {e}"))?;
    nostrblue_protocol::nips::cashu_ur::encode_psbt_ur_frames(
        &bytes,
        nostrblue_protocol::nips::cashu_ur::DEFAULT_PSBT_MAX_FRAGMENT_LENGTH,
    )
}

#[derive(Clone, Debug)]
struct ActiveReviewPlan {
    preview: WireSendPlanPreview,
    is_sweep: bool,
    rbf_original_txid: Option<String>,
}

#[component]
pub fn BtcOnChainWorkspace(
    #[props(default)]
    initial_tab: Option<String>,
    #[props(default)]
    external_prefill: Option<Signal<Option<BtcOnChainPrefillAction>>>,
    #[props(default)]
    on_tab_change: Option<EventHandler<Option<String>>>,
) -> Element {
    let auth = auth_store::AUTH_STATE.read();
    let is_authenticated = auth.is_authenticated;
    drop(auth);

    let pay_prefs = SETTINGS.resolve().payments().read().clone();
    let terms_accepted = pay_prefs.accept_btc_onchain_terms;
    let custom_esplora_display = pay_prefs
        .esplora_endpoint
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let hide_balances = is_balance_hidden();

    let mut active_tab = use_signal(|| BtcWorkspaceTab::from_param(initial_tab.as_deref()));
    let mut last_tab_param = use_signal(|| initial_tab.clone());
    if *last_tab_param.peek() != initial_tab {
        last_tab_param.set(initial_tab.clone());
        active_tab.set(BtcWorkspaceTab::from_param(initial_tab.as_deref()));
    }

    // Activation & auto-sync state
    let mut activating = use_signal(|| false);
    let mut activation_error = use_signal(|| Option::<String>::None);
    let mut init_attempted = use_signal(|| false);

    // Receive panel state
    let mut rotating_addr = use_signal(|| false);
    let mut receive_notice = use_signal(|| Option::<String>::None);
    let mut nipa3_warning_modal_open = use_signal(|| false);
    let mut nipa3_publishing = use_signal(|| false);
    let mut nipa3_status_msg = use_signal(|| Option::<String>::None);

    // Send panel state
    let mut send_input = use_signal(String::new);
    let mut send_amount_sats = use_signal(|| Option::<u64>::None);
    let mut send_memo_hint = use_signal(|| Option::<String>::None);
    let mut fee_selection = use_signal(|| FeeTierSelection::Normal);
    let mut custom_fee_rate = use_signal(|| "5.0".to_string());
    let mut enable_rbf = use_signal(|| true);
    let mut building_preview = use_signal(|| false);
    let mut send_error = use_signal(|| Option::<String>::None);
    let mut send_success = use_signal(|| Option::<String>::None);

    // Mandatory Pre-Send Review Modal state
    let mut review_modal_open = use_signal(|| false);
    let mut active_review = use_signal(|| Option::<ActiveReviewPlan>::None);
    let mut broadcasting = use_signal(|| false);

    // Unsigned PSBT export & Signed PSBT broadcast state (supports both BIP-84 and NIP-BC)
    let mut exported_psbt_b64 = use_signal(|| Option::<String>::None);
    let mut exported_psbt_hex = use_signal(|| Option::<String>::None);
    let mut psbt_export_format = use_signal(|| PsbtExportFormat::Base64);
    #[cfg(feature = "cashu")]
    let mut exported_psbt_ur_frames = use_signal(Vec::<String>::new);
    #[cfg(feature = "cashu")]
    let mut psbt_ur_frame_idx = use_signal(|| 0usize);
    #[cfg(feature = "cashu")]
    let mut psbt_ur_playing = use_signal(|| true);
    #[cfg(feature = "cashu")]
    let psbt_ur_anim_guard = use_stale_guard();
    let mut show_funding_psbt_import = use_signal(|| false);
    let mut signed_psbt_input = use_signal(String::new);
    #[cfg(feature = "cashu")]
    let mut ur_import_buffer = use_signal(Vec::<String>::new);
    #[cfg(feature = "cashu")]
    let mut ur_import_progress = use_signal(|| Option::<String>::None);
    let mut psbt_broadcasting = use_signal(|| false);
    let mut psbt_error = use_signal(|| Option::<String>::None);
    let mut psbt_success = use_signal(|| Option::<String>::None);

    // UTXO & Activity controls
    let mut show_all_modes_utxos = use_signal(|| false);
    let mut utxo_busy = use_signal(|| Option::<String>::None);
    let mut editing_utxo_outpoint = use_signal(|| Option::<String>::None);
    let mut editing_utxo_label = use_signal(String::new);
    let mut show_all_modes_txs = use_signal(|| false);

    // RBF Bump Fee Modal state
    let mut rbf_modal_open = use_signal(|| false);
    let mut rbf_target_tx = use_signal(|| Option::<BtcTxView>::None);
    let mut rbf_new_rate_input = use_signal(|| "15.0".to_string());
    let mut rbf_error = use_signal(|| Option::<String>::None);
    let mut rbf_loading = use_signal(|| false);

    // Ambiguous spend-lock release confirmation modal state
    let mut release_lock_modal_open = use_signal(|| false);
    let mut release_lock_txid = use_signal(|| Option::<String>::None);
    let mut releasing_lock = use_signal(|| false);
    let mut release_lock_error = use_signal(|| Option::<String>::None);
    let mut release_lock_notice = use_signal(|| Option::<String>::None);

    // Archived legacy BTC Funding Key scan & sweep state
    let mut legacy_scanning = use_signal(|| false);
    let mut legacy_sweeping = use_signal(|| false);
    let mut legacy_scan_results =
        use_signal(|| Option::<Vec<btc::WireLegacyMnemonicSweepResult>>::None);
    let mut legacy_feedback = use_signal(|| Option::<Result<String, String>>::None);

    // Review-modal watch-only PSBT format & animated BC-UR state
    let mut review_psbt_format = use_signal(|| PsbtExportFormat::Base64);
    #[cfg(feature = "cashu")]
    let mut review_ur_frame_idx = use_signal(|| 0usize);
    #[cfg(feature = "cashu")]
    let review_ur_anim_guard = use_stale_guard();

    // Animate multi-frame BC-UR `ur:crypto-psbt` QR in the Send tab export card.
    #[cfg(feature = "cashu")]
    use_effect(move || {
        let fmt = *psbt_export_format.read();
        let playing = *psbt_ur_playing.read();
        let frame_count = exported_psbt_ur_frames.read().len();
        let stamp = psbt_ur_anim_guard.bump();
        if fmt != PsbtExportFormat::UrQr || !playing || frame_count <= 1 {
            return;
        }
        spawn(async move {
            loop {
                crate::platform::timer::sleep_ms(350).await;
                if psbt_ur_anim_guard.is_stale(stamp) {
                    return;
                }
                let len = exported_psbt_ur_frames.peek().len();
                if len <= 1 || !*psbt_ur_playing.peek() {
                    return;
                }
                let next = (*psbt_ur_frame_idx.peek() + 1) % len;
                psbt_ur_frame_idx.set(next);
            }
        });
    });

    // Animate multi-frame BC-UR `ur:crypto-psbt` QR in the Review Modal when watch-only PSBT is open.
    #[cfg(feature = "cashu")]
    use_effect(move || {
        let open_now = *review_modal_open.read();
        let fmt = *review_psbt_format.read();
        let frame_count = active_review
            .read()
            .as_ref()
            .and_then(|p| encode_psbt_b64_to_ur_frames(&p.preview.unsigned_psbt_base64).ok())
            .map(|v| v.len())
            .unwrap_or(0);
        let stamp = review_ur_anim_guard.bump();
        if !open_now || fmt != PsbtExportFormat::UrQr || frame_count <= 1 {
            return;
        }
        spawn(async move {
            loop {
                crate::platform::timer::sleep_ms(350).await;
                if review_ur_anim_guard.is_stale(stamp) {
                    return;
                }
                let next = (*review_ur_frame_idx.peek() + 1) % frame_count;
                review_ur_frame_idx.set(next);
            }
        });
    });

    // Auto-init & sync strictly AFTER explicit opt-in (`accept_btc_onchain_terms == true`).
    use_effect(move || {
        let auth_ok = auth_store::AUTH_STATE.read().is_authenticated;
        let opted_in = SETTINGS.resolve().payments().read().accept_btc_onchain_terms;
        let _funds_ready = *onboarding::FUNDS_KEY_READY.read();
        if !auth_ok || !opted_in {
            return;
        }
        let already_init = *BTC_ONCHAIN_WALLET.resolve().initialized().peek();
        let currently_syncing = *BTC_ONCHAIN_WALLET.resolve().syncing().peek();
        if !already_init && !currently_syncing && !*init_attempted.peek() {
            init_attempted.set(true);
            spawn(async move {
                if let Err(e) = btc::init_and_sync_wallet().await {
                    log::warn!("BTC L1 auto-sync failed: {e}");
                }
            });
        }
    });

    // Hydrate BTC fiat exchange rate on mount.
    use_effect(move || {
        spawn(async move {
            crate::services::payments::btc_price::ensure_prices_fresh().await;
        });
    });

    // Consume external prefill actions (from `/wallet` QR scanner or quick-send).
    let pending_prefill = external_prefill.and_then(|sig| sig.read().clone());
    if let Some(action) = pending_prefill {
        if let Some(mut prefill_sig) = external_prefill {
            prefill_sig.set(None);
        }
        match action {
            BtcOnChainPrefillAction::Send {
                target,
                amount_sats,
            } => {
                if let Ok(parsed) = btc::parse_btc_onchain_send_input(&target) {
                    send_input.set(parsed.address);
                    if let Some(sats) = amount_sats.or(parsed.amount_sats) {
                        send_amount_sats.set(Some(sats));
                    }
                    send_memo_hint.set(parsed.label.or(parsed.message));
                } else {
                    send_input.set(target);
                    if let Some(sats) = amount_sats {
                        send_amount_sats.set(Some(sats));
                    }
                }
                active_tab.set(BtcWorkspaceTab::Send);
            }
            BtcOnChainPrefillAction::Receive => {
                active_tab.set(BtcWorkspaceTab::Receive);
            }
            BtcOnChainPrefillAction::SweepNipBc => {
                active_tab.set(BtcWorkspaceTab::Receive);
                spawn(async move {
                    let rate = BTC_ONCHAIN_WALLET.resolve().fee_tiers().peek().normal_sat_vb;
                    match btc::preview_sweep_nipbc_to_funding(rate).await {
                        Ok(preview) => {
                            active_review.set(Some(ActiveReviewPlan {
                                preview,
                                is_sweep: true,
                                rbf_original_txid: None,
                            }));
                            review_modal_open.set(true);
                        }
                        Err(e) => send_error.set(Some(e)),
                    }
                });
            }
        }
    }

    let switch_tab = use_callback(move |next: BtcWorkspaceTab| {
        active_tab.set(next);
        if let Some(cb) = on_tab_change {
            cb.call(next.as_param());
        }
    });

    let trigger_sweep_preview = use_callback(move |()| {
        send_error.set(None);
        send_success.set(None);
        building_preview.set(true);
        let rate = BTC_ONCHAIN_WALLET.resolve().fee_tiers().peek().normal_sat_vb;
        spawn(async move {
            match btc::preview_sweep_nipbc_to_funding(rate).await {
                Ok(preview) => {
                    active_review.set(Some(ActiveReviewPlan {
                        preview,
                        is_sweep: true,
                        rbf_original_txid: None,
                    }));
                    review_modal_open.set(true);
                }
                Err(e) => send_error.set(Some(e)),
            }
            building_preview.set(false);
        });
    });

    if !is_authenticated {
        return rsx! {
            div { class: "max-w-lg mx-auto my-8 rounded-2xl border border-border bg-card p-6 text-center space-y-4",
                div { class: "w-14 h-14 mx-auto rounded-full bg-orange-500/12 border border-orange-500/25 text-orange-600 dark:text-orange-400 flex items-center justify-center",
                    BitcoinIcon { class: "w-7 h-7".to_string() }
                }
                h2 { class: "text-lg font-bold text-foreground",
                    "Sign in to use On-Chain Bitcoin Wallet"
                }
                p { class: "text-sm text-muted-foreground leading-relaxed",
                    "Self-custodial Dual Bitcoin L1 wallet combining your BIP-84 Native SegWit Funding Key (bc1q…) and deterministic NIP-BC Taproot address (bc1p…)."
                }
                Link {
                    to: crate::route_paths::welcome(),
                    class: "inline-flex items-center justify-center gap-2 px-4 py-2.5 rounded-xl bg-orange-500 hover:bg-orange-600 text-white text-sm font-semibold transition",
                    LockIcon { class: "w-4 h-4".to_string() }
                    "Sign In or Create Account"
                }
            }
        };
    }

    // ── Opt-In Terms & Esplora Privacy Gate ──
    if !terms_accepted {
        return rsx! {
            div { class: "max-w-xl mx-auto my-4 rounded-2xl border border-border bg-card p-6 space-y-5 shadow-xs",
                div { class: "flex items-start gap-3.5",
                    div { class: "w-12 h-12 rounded-2xl bg-orange-500/12 border border-orange-500/25 text-orange-600 dark:text-orange-400 flex items-center justify-center shrink-0",
                        BitcoinIcon { class: "w-6 h-6".to_string() }
                    }
                    div { class: "space-y-1",
                        h2 { class: "text-lg font-bold text-foreground",
                            "Self-Custodial On-Chain Bitcoin (L1)"
                        }
                        p { class: "text-xs text-muted-foreground leading-relaxed",
                            "Activate direct Bitcoin Layer 1 receiving, Silent Payments sending, PSBT signing, and NIP-BC on-chain zap sweeping."
                        }
                    }
                }

                div { class: "space-y-2.5 text-xs",
                    div { class: "rounded-xl border border-border bg-muted/35 p-3.5 flex items-start gap-2.5",
                        ShieldIcon { class: "w-4 h-4 text-emerald-500 shrink-0 mt-0.5".to_string() }
                        div { class: "space-y-0.5",
                            div { class: "font-semibold text-foreground",
                                "Default: Funding Key SegWit (bc1q…, BIP-84)"
                            }
                            p { class: "text-muted-foreground leading-relaxed",
                                "Keeps unspent public keys hidden behind HASH160 on-chain and rotates receive & change addresses automatically."
                            }
                        }
                    }

                    div { class: "rounded-xl border border-border bg-muted/35 p-3.5 flex items-start gap-2.5",
                        ZapIcon { class: "w-4 h-4 text-orange-500 shrink-0 mt-0.5".to_string() }
                        div { class: "space-y-0.5",
                            div { class: "font-semibold text-foreground",
                                "Switchable: NIP-BC Taproot (bc1p…, BIP-341)"
                            }
                            p { class: "text-muted-foreground leading-relaxed",
                                "Deterministic Taproot address tied to your Nostr identity for receiving on-chain zaps (kind:8333), with 1-click sweep into Funding Key SegWit."
                            }
                        }
                    }

                    div { class: "rounded-xl border border-border bg-muted/35 p-3.5 flex items-start gap-2.5",
                        LockIcon { class: "w-4 h-4 text-blue-500 shrink-0 mt-0.5".to_string() }
                        div { class: "space-y-0.5",
                            div { class: "font-semibold text-foreground",
                                "Privacy-First Esplora Queries"
                            }
                            p { class: "text-muted-foreground leading-relaxed",
                                if let Some(ref ep) = custom_esplora_display {
                                    "Esplora is only queried after you activate. Using your custom endpoint: {ep}"
                                } else {
                                    "Esplora is never queried on app boot — only once activated here. Configure a self-hosted or .onion Esplora server anytime in Payment Settings."
                                }
                            }
                        }
                    }
                }

                if let Some(ref err) = *activation_error.read() {
                    div { class: "rounded-xl border border-destructive/35 bg-destructive/10 p-3 text-xs text-destructive",
                        "{err}"
                    }
                }

                div { class: "flex flex-wrap items-center justify-between gap-3 pt-1",
                    Link {
                        to: crate::route_paths::settings_payments(),
                        class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition",
                        SettingsIcon { class: "w-3.5 h-3.5".to_string() }
                        "Configure Esplora / Proxy"
                    }

                    button {
                        r#type: "button",
                        disabled: *activating.read(),
                        class: "inline-flex items-center gap-2 px-5 py-2.5 rounded-xl bg-orange-500 hover:bg-orange-600 text-white text-sm font-semibold transition cursor-pointer disabled:opacity-50",
                        onclick: move |_| {
                            activating.set(true);
                            activation_error.set(None);
                            spawn(async move {
                                match btc::accept_btc_onchain_terms().await {
                                    Ok(()) => {}
                                    Err(e) => activation_error.set(Some(e)),
                                }
                                activating.set(false);
                            });
                        },
                        if *activating.read() {
                            RefreshIcon { class: "w-4 h-4 animate-spin".to_string() }
                            "Enabling & Syncing…"
                        } else {
                            "Enable On-Chain Bitcoin Wallet"
                        }
                    }
                }
            }
        };
    }

    // ── Reactive Store Reads ──
    let store = BTC_ONCHAIN_WALLET.resolve();
    let mode = *store.mode().read();
    let syncing = *store.syncing().read();
    let funding_key_ready = *store.funding_key_ready().read();
    let funding_conf = *store.funding_confirmed_sats().read();
    let funding_unconf = *store.funding_unconfirmed_sats().read();
    let funding_total = funding_conf.saturating_add(funding_unconf);
    let funding_addr = store.funding_receive_address().read().clone();
    let funding_addr_idx = *store.funding_address_index().read();
    let funding_spent_warn = *store.funding_address_spent_warning().read();

    let nipbc_conf = *store.nipbc_confirmed_sats().read();
    let nipbc_unconf = *store.nipbc_unconfirmed_sats().read();
    let nipbc_total = nipbc_conf.saturating_add(nipbc_unconf);
    let nipbc_addr = store.nipbc_address().read().clone();
    let nipbc_cap = store.nipbc_signer_capability().read().clone();

    let all_utxos: Vec<BtcUtxoView> = store.utxos().read().clone();
    let all_txs: Vec<BtcTxView> = store.tx_history().read().clone();
    let fee_tiers = *store.fee_tiers().read();
    let tip_height = *store.tip_height().read();
    let legacy_count = *store.legacy_btc_mnemonics_count().read();
    let last_error = store.last_error().read().clone();
    let last_sync_at = *store.last_sync_at().read();
    let ambiguous_txid = store.ambiguous_txid().read().clone();

    let is_funding_mode = mode == OnchainBtcWalletMode::FundingKey;
    let active_conf = if is_funding_mode { funding_conf } else { nipbc_conf };
    let active_unconf = if is_funding_mode { funding_unconf } else { nipbc_unconf };
    let active_total = active_conf.saturating_add(active_unconf);
    let active_fiat = format_btc_fiat_reactive(active_total);

    let nipbc_is_watch_only = nipbc_cap != CAP_LOCAL_KEY && nipbc_cap != CAP_EXTERNAL_NIP55;
    let is_watch_only_nipbc = !is_funding_mode && nipbc_is_watch_only;

    let selected_fee_rate: f64 = match *fee_selection.read() {
        FeeTierSelection::Slow => fee_tiers.slow_sat_vb,
        FeeTierSelection::Normal => fee_tiers.normal_sat_vb,
        FeeTierSelection::Fast => fee_tiers.fast_sat_vb,
        FeeTierSelection::Custom => custom_fee_rate
            .read()
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && *v >= 1.0)
            .unwrap_or(fee_tiers.normal_sat_vb),
    };

    let parsed_send_preview = {
        let raw = send_input.read().clone();
        if raw.trim().is_empty() {
            None
        } else {
            Some(btc::parse_btc_onchain_send_input(&raw))
        }
    };

    let filtered_utxos: Vec<BtcUtxoView> = if *show_all_modes_utxos.read() {
        all_utxos.clone()
    } else {
        all_utxos
            .iter()
            .filter(|u| u.mode == mode)
            .cloned()
            .collect()
    };

    let filtered_txs: Vec<BtcTxView> = if *show_all_modes_txs.read() {
        all_txs.clone()
    } else {
        all_txs
            .iter()
            .filter(|t| t.mode == mode)
            .cloned()
            .collect()
    };

    let cur_tab = *active_tab.read();

    rsx! {
        div { class: "space-y-4",
            // ── Top Segmented Switcher + Balance Hero Card ──
            section { class: "rounded-2xl border border-border bg-card p-4 sm:p-5 space-y-4 shadow-xs",
                // Top segmented mode switcher + Sync button
                div { class: "flex flex-wrap items-center justify-between gap-2.5",
                    div {
                        class: "inline-flex items-center rounded-xl border border-border bg-muted/50 p-1 gap-1",
                        role: "tablist",
                        aria_label: "Bitcoin on-chain wallet mode",
                        button {
                            r#type: "button",
                            role: "tab",
                            "aria-selected": is_funding_mode,
                            class: if is_funding_mode {
                                "px-3 py-1.5 rounded-lg bg-card text-foreground shadow-xs text-xs font-semibold transition cursor-pointer"
                            } else {
                                "px-3 py-1.5 rounded-lg text-muted-foreground hover:text-foreground text-xs font-medium transition cursor-pointer"
                            },
                            onclick: move |_| {
                                send_error.set(None);
                                spawn(async move {
                                    let _ = btc::set_active_mode(OnchainBtcWalletMode::FundingKey).await;
                                });
                            },
                            "Funding Key · SegWit"
                        }
                        button {
                            r#type: "button",
                            role: "tab",
                            "aria-selected": !is_funding_mode,
                            class: if !is_funding_mode {
                                "px-3 py-1.5 rounded-lg bg-card text-foreground shadow-xs text-xs font-semibold transition cursor-pointer"
                            } else {
                                "px-3 py-1.5 rounded-lg text-muted-foreground hover:text-foreground text-xs font-medium transition cursor-pointer"
                            },
                            onclick: move |_| {
                                send_error.set(None);
                                spawn(async move {
                                    let _ = btc::set_active_mode(OnchainBtcWalletMode::NipBc).await;
                                });
                            },
                            "NIP-BC · Nostr Key"
                        }
                    }

                    div { class: "flex items-center gap-2 text-xs",
                        if let Some(tip) = tip_height {
                            span { class: "hidden sm:inline-flex items-center gap-1 px-2 py-1 rounded-full bg-muted text-muted-foreground font-mono text-[11px]",
                                "Block #{tip}"
                            }
                        }
                        button {
                            r#type: "button",
                            disabled: syncing,
                            aria_label: "Sync Bitcoin L1 wallet",
                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer disabled:opacity-50",
                            onclick: move |_| {
                                spawn(async move {
                                    let _ = btc::sync_wallet().await;
                                });
                            },
                            RefreshIcon {
                                class: if syncing {
                                    "w-3.5 h-3.5 animate-spin".to_string()
                                } else {
                                    "w-3.5 h-3.5".to_string()
                                },
                            }
                            if syncing { "Syncing…" } else { "Sync" }
                        }
                    }
                }

                // Balance display + sub-wallet metadata
                div { class: "flex flex-wrap items-end justify-between gap-3",
                    div { class: "space-y-1",
                        div { class: "flex flex-wrap items-center gap-2 text-xs text-muted-foreground",
                            span {
                                if is_funding_mode {
                                    "Funding Key · BIP-84 Native SegWit (bc1q…)"
                                } else {
                                    "NIP-BC · BIP-341 Taproot (bc1p…)"
                                }
                            }
                            if !is_funding_mode {
                                if nipbc_cap == CAP_LOCAL_KEY {
                                    span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 text-[10px] font-semibold",
                                        ShieldIcon { class: "w-3 h-3".to_string() }
                                        "Can Sign (Local Key)"
                                    }
                                } else if nipbc_cap == CAP_EXTERNAL_NIP55 {
                                    span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-blue-500/12 text-blue-700 dark:text-blue-300 text-[10px] font-semibold",
                                        KeyIcon { class: "w-3 h-3".to_string() }
                                        "External Signer (NIP-55 PSBT)"
                                    }
                                } else {
                                    span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-amber-500/12 text-amber-700 dark:text-amber-300 text-[10px] font-semibold",
                                        LockIcon { class: "w-3 h-3".to_string() }
                                        "Watch-Only (Export PSBT)"
                                    }
                                }
                            }
                        }

                        div { class: "flex flex-wrap items-baseline gap-2.5",
                            span { class: "text-2xl sm:text-3xl font-bold font-mono tabular-nums text-foreground",
                                if hide_balances {
                                    "••••"
                                } else {
                                    "{format_sats_exact(active_total)}"
                                }
                            }
                            if !hide_balances
                                && let Some(ref fiat) = active_fiat
                            {
                                span { class: "text-xs font-semibold text-orange-600 dark:text-orange-400 tabular-nums",
                                    "≈ {fiat}"
                                }
                            }
                        }

                        div { class: "flex flex-wrap items-center gap-3 text-[11px] text-muted-foreground",
                            if !hide_balances {
                                span { "Confirmed: {format_sats_exact(active_conf)}" }
                                if active_unconf > 0 {
                                    span { class: "text-amber-600 dark:text-amber-400 font-medium",
                                        "Pending: +{format_sats_exact(active_unconf)}"
                                    }
                                }
                            }
                            if let Some(ts) = last_sync_at {
                                span { "Synced {format_relative_timestamp(ts)}" }
                            }
                        }
                    }

                    // Combined L1 summary pill when both modes hold funds
                    if funding_total > 0 && nipbc_total > 0 && !hide_balances {
                        div { class: "text-[11px] font-mono text-muted-foreground px-2.5 py-1 rounded-lg bg-muted/50 border border-border/60",
                            "Total L1: {format_sats_exact(funding_total.saturating_add(nipbc_total))}"
                        }
                    }
                }

                // Contextual Pill Banner: when viewing Funding Key and NIP-BC holds zaps
                if is_funding_mode && nipbc_total > 0 && funding_key_ready {
                    div { class: "rounded-xl border border-orange-500/30 bg-orange-500/10 px-3.5 py-2.5 flex flex-wrap items-center justify-between gap-2",
                        div { class: "flex items-center gap-2 text-xs text-orange-800 dark:text-orange-200",
                            ZapIcon { class: "w-4 h-4 text-orange-500 shrink-0".to_string() }
                            span { class: "font-medium",
                                if hide_balances {
                                    "Funds in NIP-BC Zaps · Sweep to SegWit"
                                } else {
                                    "{format_sats_exact(nipbc_total)} in NIP-BC Zaps · Sweep to SegWit"
                                }
                            }
                        }
                        button {
                            r#type: "button",
                            disabled: *building_preview.read(),
                            class: "inline-flex items-center gap-1.5 px-3 py-1 rounded-full bg-orange-500 hover:bg-orange-600 text-white text-xs font-semibold transition cursor-pointer disabled:opacity-50",
                            onclick: move |_| trigger_sweep_preview.call(()),
                            ArrowsExchangeIcon { class: "w-3.5 h-3.5".to_string() }
                            if *building_preview.read() { "Building…" } else { "Sweep to SegWit" }
                        }
                    }
                }

                // Contextual Prominent Action when viewing NIP-BC Taproot mode
                if !is_funding_mode {
                    div { class: "rounded-xl border border-border bg-muted/30 p-3 flex flex-wrap items-center justify-between gap-2.5",
                        div { class: "min-w-0 space-y-0.5",
                            div { class: "text-[11px] font-medium text-muted-foreground",
                                "Deterministic NIP-BC Taproot Address"
                            }
                            if let Some(ref addr) = nipbc_addr {
                                div { class: "text-xs font-mono text-foreground break-all",
                                    "{truncate_middle(addr, 18, 12)}"
                                }
                            }
                        }
                        div { class: "flex flex-wrap items-center gap-2 shrink-0",
                            if let Some(ref addr) = nipbc_addr {
                                CopyButton {
                                    value: addr.clone(),
                                    label: Some(tr("common.copy")),
                                }
                            }
                            if nipbc_total > 0 && funding_key_ready {
                                button {
                                    r#type: "button",
                                    disabled: *building_preview.read(),
                                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl bg-orange-500 hover:bg-orange-600 text-white text-xs font-semibold transition cursor-pointer disabled:opacity-50",
                                    onclick: move |_| trigger_sweep_preview.call(()),
                                    ArrowsExchangeIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Sweep to Funding Key SegWit (bc1q…)"
                                }
                            }
                        }
                    }
                }

                // Missing Funding Key inline notice when in Funding Key mode
                if is_funding_mode && !funding_key_ready {
                    div { class: "rounded-xl border border-amber-500/35 bg-amber-500/10 p-3.5 flex flex-wrap items-center justify-between gap-3 text-xs",
                        div { class: "flex items-start gap-2 text-amber-800 dark:text-amber-200",
                            KeyIcon { class: "w-4 h-4 shrink-0 mt-0.5 text-amber-500".to_string() }
                            span {
                                "Set up your 24-word Funding Recovery Phrase to activate BIP-84 Native SegWit (bc1q…) addresses."
                            }
                        }
                        button {
                            r#type: "button",
                            class: "px-3 py-1.5 rounded-lg bg-orange-500 hover:bg-orange-600 text-white font-semibold cursor-pointer shrink-0",
                            onclick: move |_| {
                                *onboarding::FUNDS_KEY_MODAL_OPEN.write() = true;
                            },
                            "Set Up Funding Key"
                        }
                    }
                }

                // Ambiguous broadcast alert banner
                if let Some(ref amb_tx) = ambiguous_txid {
                    {
                        let amb_tx_for_modal = amb_tx.clone();
                        rsx! {
                            div { class: "rounded-xl border border-amber-500/40 bg-amber-500/10 p-3 text-xs text-amber-800 dark:text-amber-200 flex flex-wrap items-center justify-between gap-2",
                                div { class: "flex items-start gap-2 min-w-0",
                                    AlertTriangleIcon { class: "w-4 h-4 text-amber-500 shrink-0 mt-0.5".to_string() }
                                    div { class: "space-y-0.5",
                                        div { class: "font-semibold", "Unconfirmed / Ambiguous Broadcast" }
                                        p {
                                            "Tx {truncate_middle(amb_tx, 10, 8)} returned an uncertain transport status. Spent inputs stay locked until reconciled with Esplora."
                                        }
                                    }
                                }
                                div { class: "flex flex-wrap items-center gap-1.5 shrink-0",
                                    button {
                                        r#type: "button",
                                        disabled: syncing,
                                        class: "px-3 py-1 rounded-lg border border-amber-500/40 hover:bg-amber-500/20 font-semibold cursor-pointer shrink-0 disabled:opacity-50",
                                        onclick: move |_| {
                                            release_lock_notice.set(None);
                                            spawn(async move {
                                                let _ = btc::sync_wallet().await;
                                            });
                                        },
                                        "Reconcile Now"
                                    }
                                    button {
                                        r#type: "button",
                                        disabled: syncing || *releasing_lock.read(),
                                        class: "px-3 py-1 rounded-lg border border-destructive/40 bg-destructive/10 hover:bg-destructive/20 text-destructive font-semibold cursor-pointer shrink-0 disabled:opacity-50",
                                        onclick: move |_| {
                                            release_lock_error.set(None);
                                            release_lock_notice.set(None);
                                            release_lock_txid.set(Some(amb_tx_for_modal.clone()));
                                            release_lock_modal_open.set(true);
                                        },
                                        "Release Lock…"
                                    }
                                }
                            }
                        }
                    }
                }

                if let Some(ref notice) = *release_lock_notice.read() {
                    div { class: "rounded-xl border border-emerald-500/35 bg-emerald-500/10 p-3 text-xs text-emerald-700 dark:text-emerald-300 flex items-center gap-2",
                        CheckCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                        span { "{notice}" }
                    }
                }

                if legacy_count > 0 {
                    {
                        let scan_results_opt = legacy_scan_results.read().clone();
                        let (scanned_total_found, scanned_total_sweepable, scanned_total_utxos, scanned_total_fee) =
                            scan_results_opt.as_ref().map_or((0u64, 0u64, 0usize, 0u64), |list| {
                                list.iter().fold((0u64, 0u64, 0usize, 0u64), |acc, r| {
                                    (
                                        acc.0.saturating_add(r.total_found_sats),
                                        acc.1.saturating_add(r.sweepable_sats),
                                        acc.2.saturating_add(r.utxo_count),
                                        acc.3.saturating_add(r.fee_sats),
                                    )
                                })
                            });
                        let legacy_busy = *legacy_scanning.read() || *legacy_sweeping.read();
                        rsx! {
                            div { class: "rounded-xl border border-emerald-500/35 bg-emerald-500/8 p-3.5 space-y-2.5 text-xs",
                                div { class: "flex flex-wrap items-start justify-between gap-2.5",
                                    div { class: "flex items-start gap-2 min-w-0",
                                        KeyIcon { class: "w-4 h-4 text-emerald-600 dark:text-emerald-400 shrink-0 mt-0.5".to_string() }
                                        div { class: "space-y-0.5",
                                            div { class: "font-semibold text-foreground",
                                                "Archived Legacy Funding Key Phrase(s) ({legacy_count})"
                                            }
                                            p { class: "text-[11px] text-muted-foreground leading-relaxed",
                                                "Scan your archived BIP-39 phrase(s) for any remaining BIP-84 Bitcoin and sweep them into your active SegWit wallet."
                                            }
                                        }
                                    }
                                    div { class: "flex flex-wrap items-center gap-2 shrink-0",
                                        button {
                                            r#type: "button",
                                            disabled: legacy_busy || !funding_key_ready,
                                            class: "px-3 py-1.5 rounded-lg border border-emerald-500/40 bg-background hover:bg-accent text-[11px] font-semibold text-foreground transition cursor-pointer disabled:opacity-50",
                                            onclick: move |_| {
                                                let rate = BTC_ONCHAIN_WALLET
                                                    .resolve()
                                                    .fee_tiers()
                                                    .peek()
                                                    .normal_sat_vb;
                                                legacy_scanning.set(true);
                                                legacy_feedback.set(None);
                                                spawn(async move {
                                                    match btc::scan_archived_legacy_btc_mnemonics(rate).await {
                                                        Ok(results) => {
                                                            let total_found: u64 = results
                                                                .iter()
                                                                .map(|r| r.total_found_sats)
                                                                .sum();
                                                            let total_sweep: u64 = results
                                                                .iter()
                                                                .map(|r| r.sweepable_sats)
                                                                .sum();
                                                            legacy_scan_results.set(Some(results));
                                                            if total_found == 0 {
                                                                legacy_feedback.set(Some(Ok(
                                                                    "No spendable BIP-84 Bitcoin found on archived phrase(s).".to_string(),
                                                                )));
                                                            } else if total_sweep == 0 {
                                                                legacy_feedback.set(Some(Ok(format!(
                                                                    "Found {} on archived phrase(s), below the sweep fee + dust floor at {:.1} sat/vB.",
                                                                    format_sats_exact(total_found),
                                                                    rate
                                                                ))));
                                                            }
                                                        }
                                                        Err(e) => legacy_feedback.set(Some(Err(e))),
                                                    }
                                                    legacy_scanning.set(false);
                                                });
                                            },
                                            if *legacy_scanning.read() {
                                                "Scanning…"
                                            } else {
                                                "Scan Legacy BTC"
                                            }
                                        }
                                        if scanned_total_sweepable > 0 && funding_key_ready {
                                            button {
                                                r#type: "button",
                                                disabled: legacy_busy,
                                                class: "px-3 py-1.5 rounded-lg bg-emerald-600 hover:bg-emerald-700 text-white text-[11px] font-semibold transition cursor-pointer disabled:opacity-50",
                                                onclick: move |_| {
                                                    let rate = BTC_ONCHAIN_WALLET
                                                        .resolve()
                                                        .fee_tiers()
                                                        .peek()
                                                        .normal_sat_vb;
                                                    legacy_sweeping.set(true);
                                                    legacy_feedback.set(None);
                                                    spawn(async move {
                                                        match btc::sweep_archived_legacy_btc_mnemonics(rate).await {
                                                            Ok(results) => {
                                                                let swept: u64 = results
                                                                    .iter()
                                                                    .filter(|r| r.signed.is_some())
                                                                    .map(|r| r.sweepable_sats)
                                                                    .sum();
                                                                let txids: Vec<String> = results
                                                                    .iter()
                                                                    .filter_map(|r| r.signed.as_ref().map(|s| s.txid.clone()))
                                                                    .collect();
                                                                legacy_scan_results.set(None);
                                                                if txids.is_empty() {
                                                                    legacy_feedback.set(Some(Ok(
                                                                        "No spendable BIP-84 Bitcoin remained to sweep.".to_string(),
                                                                    )));
                                                                } else {
                                                                    legacy_feedback.set(Some(Ok(format!(
                                                                        "Swept {} across {} tx(s) into your active SegWit wallet ({}).",
                                                                        format_sats_exact(swept),
                                                                        txids.len(),
                                                                        txids.join(", ")
                                                                    ))));
                                                                }
                                                            }
                                                            Err(e) => legacy_feedback.set(Some(Err(e))),
                                                        }
                                                        legacy_sweeping.set(false);
                                                    });
                                                },
                                                if *legacy_sweeping.read() {
                                                    "Sweeping…"
                                                } else {
                                                    "Sweep {format_sats_exact(scanned_total_sweepable)}"
                                                }
                                            }
                                        }
                                        Link {
                                            to: crate::route_paths::settings_payments(),
                                            class: "text-[11px] text-primary font-semibold hover:underline shrink-0",
                                            "Settings"
                                        }
                                    }
                                }

                                if scanned_total_sweepable > 0 {
                                    div { class: "rounded-lg border border-emerald-500/25 bg-background/70 px-3 py-2 text-[11px] text-foreground flex flex-wrap items-center justify-between gap-2",
                                        span {
                                            "Found {format_sats_exact(scanned_total_found)} across {scanned_total_utxos} UTXO(s)"
                                        }
                                        span { class: "font-mono text-muted-foreground",
                                            "Net: {format_sats_exact(scanned_total_sweepable)} (est. fee {format_sats_exact(scanned_total_fee)})"
                                        }
                                    }
                                }

                                if let Some(ref fb) = *legacy_feedback.read() {
                                    if let Ok(msg) = fb {
                                        p { class: "text-[11px] text-emerald-700 dark:text-emerald-300 break-all", "{msg}" }
                                    } else if let Err(err) = fb {
                                        p { class: "text-[11px] text-destructive break-all", "{err}" }
                                    }
                                }
                            }
                        }
                    }
                }

                if let Some(ref err) = last_error {
                    div { class: "rounded-xl border border-destructive/35 bg-destructive/10 p-3 text-xs text-destructive",
                        "{err}"
                    }
                }
            }

            // ── Sub-Tabs Bar ──
            nav {
                class: "flex items-center gap-1 overflow-x-auto border-b border-border/70",
                role: "tablist",
                aria_label: "Bitcoin on-chain tabs",
                for t in [
                    BtcWorkspaceTab::Receive,
                    BtcWorkspaceTab::Send,
                    BtcWorkspaceTab::Utxos,
                    BtcWorkspaceTab::Activity,
                ] {
                    {
                        let selected = cur_tab == t;
                        rsx! {
                            button {
                                key: "{t.label()}",
                                r#type: "button",
                                role: "tab",
                                "aria-selected": selected,
                                class: if selected {
                                    "px-4 py-2.5 text-xs font-semibold text-foreground border-b-2 border-orange-500 -mb-px transition whitespace-nowrap cursor-pointer"
                                } else {
                                    "px-4 py-2.5 text-xs font-medium text-muted-foreground hover:text-foreground border-b-2 border-transparent -mb-px transition whitespace-nowrap cursor-pointer"
                                },
                                onclick: move |_| switch_tab.call(t),
                                {t.display_label()}
                            }
                        }
                    }
                }
            }

            // ── Active Tab Body ──
            match cur_tab {
                BtcWorkspaceTab::Receive => {
                    let display_addr = if is_funding_mode {
                        funding_addr.clone()
                    } else {
                        nipbc_addr.clone()
                    };
                    let badge_label = if is_funding_mode {
                        format!("m/84'/0'/0'/0/{funding_addr_idx}")
                    } else {
                        "NIP-BC Taproot".to_string()
                    };

                    rsx! {
                        section { class: "rounded-2xl border border-border bg-card p-5 space-y-4 shadow-xs",
                            div { class: "flex flex-wrap items-center justify-between gap-2",
                                div { class: "flex items-center gap-2",
                                    DownloadIcon { class: "w-4 h-4 text-emerald-500".to_string() }
                                    h3 { class: "text-sm font-bold text-foreground",
                                        if is_funding_mode {
                                            {format!("{} {} ({})", tr("wallets.receive"), tr("wallets.bitcoin"), tr("wallets.onchain"))}
                                        } else {
                                            "Receive NIP-BC On-Chain Zaps (Taproot)"
                                        }
                                    }
                                }
                                span { class: "px-2.5 py-0.5 rounded-full bg-muted text-muted-foreground font-mono text-[11px] font-medium",
                                    "{badge_label}"
                                }
                            }

                            if is_funding_mode && funding_spent_warn {
                                div { class: "rounded-xl border border-amber-500/40 bg-amber-500/10 p-3 flex items-start gap-2 text-xs text-amber-800 dark:text-amber-200",
                                    AlertTriangleIcon { class: "w-4 h-4 text-amber-500 shrink-0 mt-0.5".to_string() }
                                    div { class: "space-y-1",
                                        div { class: "font-semibold", "Spent Address Reuse Warning" }
                                        p {
                                            "This Funding Key address has already been spent on-chain, revealing its public key. Rotate to the next unused bc1q… address before receiving new funds."
                                        }
                                    }
                                }
                            }

                            if let Some(ref addr) = display_addr {
                                div { class: "flex flex-col items-center gap-3 py-2 text-center",
                                    div { class: "bg-white p-3.5 rounded-2xl shadow-xs",
                                        QrCodeSvg {
                                            value: addr.clone(),
                                            label: format!("Bitcoin on-chain receive address ({badge_label})"),
                                            class: "w-48 h-48".to_string(),
                                        }
                                    }

                                    div { class: "max-w-md w-full rounded-xl border border-border bg-muted/35 px-3.5 py-2.5 font-mono text-xs text-foreground break-all select-all",
                                        "{addr}"
                                    }

                                    div { class: "flex flex-wrap items-center justify-center gap-2",
                                        CopyButton {
                                            value: addr.clone(),
                                            label: Some("Copy Address".to_string()),
                                        }

                                        if is_funding_mode {
                                            button {
                                                r#type: "button",
                                                disabled: *rotating_addr.read(),
                                                class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer disabled:opacity-50",
                                                onclick: move |_| {
                                                    rotating_addr.set(true);
                                                    receive_notice.set(None);
                                                    spawn(async move {
                                                        match btc::allocate_next_funding_address().await {
                                                            Ok((_, idx, warn)) => {
                                                                receive_notice.set(Some(
                                                                    warn.unwrap_or_else(|| {
                                                                        format!("Rotated to fresh receive address m/84'/0'/0'/0/{idx}.")
                                                                    }),
                                                                ));
                                                            }
                                                            Err(e) => receive_notice.set(Some(e)),
                                                        }
                                                        rotating_addr.set(false);
                                                    });
                                                },
                                                RefreshIcon {
                                                    class: if *rotating_addr.read() {
                                                        "w-3.5 h-3.5 animate-spin".to_string()
                                                    } else {
                                                        "w-3.5 h-3.5".to_string()
                                                    },
                                                }
                                                "Next Unused Address"
                                            }
                                        }

                                        {
                                            #[cfg(feature = "external_payment_uris")]
                                            {
                                                let uri = format!("bitcoin:{addr}");
                                                rsx! {
                                                    a {
                                                        href: "{uri}",
                                                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition",
                                                        ExternalLinkIcon { class: "w-3.5 h-3.5".to_string() }
                                                        "Open URI"
                                                    }
                                                }
                                            }
                                            #[cfg(not(feature = "external_payment_uris"))]
                                            {
                                                rsx! {}
                                            }
                                        }
                                    }

                                    if let Some(ref msg) = *receive_notice.read() {
                                        p { class: "text-xs text-muted-foreground", "{msg}" }
                                    }

                                    // Static-address NIP-A3 `kind:10133` publish option with explicit warning
                                    div { class: "w-full max-w-md pt-3 border-t border-border/60 space-y-2 text-start",
                                        div { class: "flex flex-wrap items-center justify-between gap-2",
                                            span { class: "text-[11px] text-muted-foreground",
                                                "Want to advertise an on-chain address on your Nostr profile (NIP-A3 kind:10133)?"
                                            }
                                            button {
                                                r#type: "button",
                                                class: "px-2.5 py-1 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-semibold text-foreground transition cursor-pointer",
                                                onclick: move |_| {
                                                    nipa3_status_msg.set(None);
                                                    nipa3_warning_modal_open.set(true);
                                                },
                                                "Publish to NIP-A3…"
                                            }
                                        }
                                        if let Some(ref st) = *nipa3_status_msg.read() {
                                            p { class: "text-[11px] text-emerald-600 dark:text-emerald-400", "{st}" }
                                        }
                                    }
                                }
                            } else {
                                div { class: "rounded-xl border border-dashed border-border bg-muted/30 p-6 text-center text-xs text-muted-foreground",
                                    if is_funding_mode && !funding_key_ready {
                                        "Set up your 24-word Funding Key above to generate BIP-84 bc1q… receive addresses."
                                    } else {
                                        "Tap Sync above to derive and load your receiving address."
                                    }
                                }
                            }
                        }
                    }
                }

                BtcWorkspaceTab::Send => rsx! {
                    section { class: "rounded-2xl border border-border bg-card p-5 space-y-4 shadow-xs",
                        div { class: "flex flex-wrap items-center justify-between gap-2",
                            div { class: "flex items-center gap-2",
                                SendIcon { class: "w-4 h-4 text-orange-500".to_string() }
                                h3 { class: "text-sm font-bold text-foreground",
                                    if is_funding_mode {
                                        {format!("{} {} ({})", tr("wallets.send"), tr("wallets.bitcoin"), tr("wallets.onchain"))}
                                    } else {
                                        "Send Bitcoin from NIP-BC (Taproot)"
                                    }
                                }
                            }
                            span { class: "text-[11px] font-mono text-muted-foreground",
                                if hide_balances {
                                    "Available: ••••"
                                } else {
                                    "Available: {format_sats_exact(active_total)}"
                                }
                            }
                        }

                        // Recipient input (mainnet address / BIP-352 sp1... / BIP-321 bitcoin:...)
                        div { class: "space-y-1.5",
                            label { class: "text-xs font-medium text-muted-foreground",
                                "Recipient Address, Silent Payment (sp1…), or BIP-321 URI"
                            }
                            input {
                                r#type: "text",
                                aria_label: "Bitcoin recipient address, Silent Payment sp1, or bitcoin URI",
                                placeholder: "bc1q…, bc1p…, sp1…, 1…, 3…, or bitcoin:…",
                                value: "{send_input}",
                                disabled: *building_preview.read() || *broadcasting.read(),
                                class: "w-full rounded-xl border border-border bg-background px-3.5 py-2.5 text-xs font-mono text-foreground placeholder:text-muted-foreground/60 focus:outline-none focus:ring-2 focus:ring-primary/40",
                                oninput: move |evt| {
                                    let val = evt.value();
                                    send_error.set(None);
                                    send_success.set(None);
                                    if val.trim().to_ascii_lowercase().starts_with("bitcoin:")
                                        && let Ok(parsed) = btc::parse_btc_onchain_send_input(&val)
                                    {
                                        send_input.set(parsed.address);
                                        if let Some(sats) = parsed.amount_sats {
                                            send_amount_sats.set(Some(sats));
                                        }
                                        send_memo_hint.set(parsed.label.or(parsed.message));
                                    } else {
                                        send_input.set(val);
                                    }
                                },
                            }
                            if let Some(ref parse_res) = parsed_send_preview {
                                match parse_res {
                                    Ok(parsed) => rsx! {
                                        div { class: "flex flex-wrap items-center gap-1.5 text-[11px]",
                                            if parsed.is_silent_payment {
                                                span { class: "px-2 py-0.5 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 font-semibold",
                                                    "BIP-352 Silent Payment detected"
                                                }
                                            } else {
                                                span { class: "px-2 py-0.5 rounded-full bg-muted text-muted-foreground font-medium",
                                                    "Valid mainnet Bitcoin address"
                                                }
                                            }
                                            if let Some(ref hint) = *send_memo_hint.read() {
                                                span { class: "text-muted-foreground truncate", "· {hint}" }
                                            }
                                        }
                                    },
                                    Err(err_msg) => rsx! {
                                        p { class: "text-[11px] text-destructive", "{err_msg}" }
                                    },
                                }
                            }
                        }

                        // Amount input (sats / fiat toggle)
                        WalletAmountInput {
                            asset: AmountAsset::BtcSats,
                            amount_native: send_amount_sats,
                            max_native: (active_total > 0).then_some(active_total),
                            label: "Amount".to_string(),
                            disabled: *building_preview.read() || *broadcasting.read(),
                            min_hint: Some(294),
                        }

                        // Live Fee Rate Selector (Slow / Normal / Fast / Custom) + RBF toggle
                        div { class: "space-y-2.5 pt-1",
                            div { class: "flex flex-wrap items-center justify-between gap-2",
                                label { class: "text-xs font-medium text-muted-foreground",
                                    "Network Fee Rate (sat/vB)"
                                }
                                button {
                                    r#type: "button",
                                    class: "text-[11px] text-primary hover:underline cursor-pointer",
                                    onclick: move |_| {
                                        spawn(async move {
                                            let _ = btc::fetch_live_fee_tiers().await;
                                        });
                                    },
                                    "Refresh fees"
                                }
                            }

                            div { class: "grid grid-cols-2 sm:grid-cols-4 gap-2",
                                for (tier, title, rate_label) in [
                                    (FeeTierSelection::Slow, "Slow", format!("{:.1} sat/vB", fee_tiers.slow_sat_vb)),
                                    (FeeTierSelection::Normal, "Normal", format!("{:.1} sat/vB", fee_tiers.normal_sat_vb)),
                                    (FeeTierSelection::Fast, "Fast", format!("{:.1} sat/vB", fee_tiers.fast_sat_vb)),
                                    (FeeTierSelection::Custom, "Custom", "Manual".to_string()),
                                ] {
                                    {
                                        let active = *fee_selection.read() == tier;
                                        rsx! {
                                            button {
                                                key: "{title}",
                                                r#type: "button",
                                                class: if active {
                                                    "rounded-xl border-2 border-orange-500 bg-orange-500/8 px-3 py-2 text-start transition cursor-pointer"
                                                } else {
                                                    "rounded-xl border border-border bg-background hover:bg-accent px-3 py-2 text-start transition cursor-pointer"
                                                },
                                                onclick: move |_| fee_selection.set(tier),
                                                div { class: "text-xs font-semibold text-foreground", "{title}" }
                                                div { class: "text-[11px] font-mono text-muted-foreground", "{rate_label}" }
                                            }
                                        }
                                    }
                                }
                            }

                            if *fee_selection.read() == FeeTierSelection::Custom {
                                div { class: "flex items-center gap-2",
                                    input {
                                        r#type: "number",
                                        min: "1",
                                        step: "0.5",
                                        aria_label: "Custom fee rate in satoshis per virtual byte",
                                        value: "{custom_fee_rate}",
                                        class: "w-32 rounded-xl border border-border bg-background px-3 py-1.5 text-xs font-mono text-foreground focus:outline-none focus:ring-2 focus:ring-primary/40",
                                        oninput: move |evt| custom_fee_rate.set(evt.value()),
                                    }
                                    span { class: "text-xs text-muted-foreground", "sat/vB (min 1.0)" }
                                }
                            }

                            label { class: "flex items-center gap-2 text-xs text-foreground cursor-pointer select-none pt-1",
                                input {
                                    r#type: "checkbox",
                                    checked: *enable_rbf.read(),
                                    onchange: move |evt| enable_rbf.set(evt.checked()),
                                }
                                span { "Enable Replace-By-Fee (BIP-125 RBF) so you can bump fee if unconfirmed" }
                            }
                        }

                        if let Some(ref err) = *send_error.read() {
                            div { class: "rounded-xl border border-destructive/35 bg-destructive/10 p-3 text-xs text-destructive",
                                "{err}"
                            }
                        }
                        if let Some(ref ok) = *send_success.read() {
                            div { class: "rounded-xl border border-emerald-500/35 bg-emerald-500/10 p-3 text-xs text-emerald-700 dark:text-emerald-300 flex items-center gap-2",
                                CheckCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                                span { class: "break-all", "{ok}" }
                            }
                        }

                        // Primary Send / Build Unsigned PSBT action (supports both BIP-84 and NIP-BC)
                        div { class: "flex flex-wrap items-center gap-2 pt-1",
                            if is_watch_only_nipbc {
                                button {
                                    r#type: "button",
                                    disabled: *building_preview.read()
                                        || send_input.read().trim().is_empty()
                                        || send_amount_sats.read().is_none(),
                                    class: "px-5 py-2.5 rounded-xl bg-orange-500 hover:bg-orange-600 text-white text-sm font-semibold transition cursor-pointer disabled:opacity-50",
                                    onclick: move |_| {
                                        let raw = send_input.peek().clone();
                                        let Some(sats) = *send_amount_sats.peek() else {
                                            return;
                                        };
                                        let parsed = match btc::parse_btc_onchain_send_input(&raw) {
                                            Ok(p) => p,
                                            Err(e) => {
                                                send_error.set(Some(e));
                                                return;
                                            }
                                        };
                                        let rbf = *enable_rbf.peek();
                                        building_preview.set(true);
                                        send_error.set(None);
                                        exported_psbt_b64.set(None);
                                        exported_psbt_hex.set(None);
                                        #[cfg(feature = "cashu")]
                                        {
                                            exported_psbt_ur_frames.set(Vec::new());
                                            psbt_ur_frame_idx.set(0);
                                        }
                                        spawn(async move {
                                            match btc::build_unsigned_psbt(
                                                mode,
                                                vec![(parsed.address, sats)],
                                                selected_fee_rate,
                                                rbf,
                                            )
                                            .await
                                            {
                                                Ok(prev) => {
                                                    let hx = btc::psbt_base64_to_hex(
                                                        &prev.unsigned_psbt_base64,
                                                    )
                                                    .ok();
                                                    #[cfg(feature = "cashu")]
                                                    {
                                                        let frames = encode_psbt_b64_to_ur_frames(
                                                            &prev.unsigned_psbt_base64,
                                                        )
                                                        .unwrap_or_default();
                                                        exported_psbt_ur_frames.set(frames);
                                                        psbt_ur_frame_idx.set(0);
                                                        psbt_ur_playing.set(true);
                                                    }
                                                    exported_psbt_b64
                                                        .set(Some(prev.unsigned_psbt_base64));
                                                    exported_psbt_hex.set(hx);
                                                    show_funding_psbt_import.set(true);
                                                }
                                                Err(e) => send_error.set(Some(e)),
                                            }
                                            building_preview.set(false);
                                        });
                                    },
                                    if *building_preview.read() {
                                        "Building Unsigned PSBT…"
                                    } else {
                                        "Build Unsigned PSBT"
                                    }
                                }
                            } else {
                                button {
                                    r#type: "button",
                                    disabled: *building_preview.read()
                                        || send_input.read().trim().is_empty()
                                        || send_amount_sats.read().is_none(),
                                    class: "px-5 py-2.5 rounded-xl bg-orange-500 hover:bg-orange-600 text-white text-sm font-semibold transition cursor-pointer disabled:opacity-50",
                                    onclick: move |_| {
                                        let raw = send_input.peek().clone();
                                        let Some(sats) = *send_amount_sats.peek() else {
                                            return;
                                        };
                                        let parsed = match btc::parse_btc_onchain_send_input(&raw) {
                                            Ok(p) => p,
                                            Err(e) => {
                                                send_error.set(Some(e));
                                                return;
                                            }
                                        };
                                        let rbf = *enable_rbf.peek();
                                        building_preview.set(true);
                                        send_error.set(None);
                                        send_success.set(None);
                                        spawn(async move {
                                            match btc::preview_send(
                                                mode,
                                                vec![(parsed.address, sats)],
                                                selected_fee_rate,
                                                rbf,
                                            )
                                            .await
                                            {
                                                Ok(preview) => {
                                                    active_review.set(Some(ActiveReviewPlan {
                                                        preview,
                                                        is_sweep: false,
                                                        rbf_original_txid: None,
                                                    }));
                                                    review_modal_open.set(true);
                                                }
                                                Err(e) => send_error.set(Some(e)),
                                            }
                                            building_preview.set(false);
                                        });
                                    },
                                    if *building_preview.read() {
                                        "Calculating Exact Fee…"
                                    } else {
                                        "Review Transaction"
                                    }
                                }

                                // Secondary air-gapped / hardware-signer export available in BOTH BIP-84 & NIP-BC modes
                                button {
                                    r#type: "button",
                                    disabled: *building_preview.read()
                                        || send_input.read().trim().is_empty()
                                        || send_amount_sats.read().is_none(),
                                    class: "px-4 py-2.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-semibold text-foreground transition cursor-pointer disabled:opacity-50",
                                    onclick: move |_| {
                                        let raw = send_input.peek().clone();
                                        let Some(sats) = *send_amount_sats.peek() else {
                                            return;
                                        };
                                        let parsed = match btc::parse_btc_onchain_send_input(&raw) {
                                            Ok(p) => p,
                                            Err(e) => {
                                                send_error.set(Some(e));
                                                return;
                                            }
                                        };
                                        let rbf = *enable_rbf.peek();
                                        building_preview.set(true);
                                        send_error.set(None);
                                        exported_psbt_b64.set(None);
                                        exported_psbt_hex.set(None);
                                        #[cfg(feature = "cashu")]
                                        {
                                            exported_psbt_ur_frames.set(Vec::new());
                                            psbt_ur_frame_idx.set(0);
                                        }
                                        spawn(async move {
                                            match btc::build_unsigned_psbt(
                                                mode,
                                                vec![(parsed.address, sats)],
                                                selected_fee_rate,
                                                rbf,
                                            )
                                            .await
                                            {
                                                Ok(prev) => {
                                                    let hx = btc::psbt_base64_to_hex(
                                                        &prev.unsigned_psbt_base64,
                                                    )
                                                    .ok();
                                                    #[cfg(feature = "cashu")]
                                                    {
                                                        let frames = encode_psbt_b64_to_ur_frames(
                                                            &prev.unsigned_psbt_base64,
                                                        )
                                                        .unwrap_or_default();
                                                        exported_psbt_ur_frames.set(frames);
                                                        psbt_ur_frame_idx.set(0);
                                                        psbt_ur_playing.set(true);
                                                    }
                                                    exported_psbt_b64
                                                        .set(Some(prev.unsigned_psbt_base64));
                                                    exported_psbt_hex.set(hx);
                                                    show_funding_psbt_import.set(true);
                                                }
                                                Err(e) => send_error.set(Some(e)),
                                            }
                                            building_preview.set(false);
                                        });
                                    },
                                    "Export Unsigned PSBT"
                                }
                            }
                        }

                        // Exported Unsigned PSBT card (Base64 / Hex / Animated BC-UR `ur:crypto-psbt`)
                        if let Some(ref b64) = *exported_psbt_b64.read() {
                            {
                                let fmt = *psbt_export_format.read();
                                #[cfg(feature = "cashu")]
                                let ur_frames = exported_psbt_ur_frames.read().clone();
                                #[cfg(feature = "cashu")]
                                let cur_ur_idx = *psbt_ur_frame_idx.read();
                                #[cfg(feature = "cashu")]
                                let cur_ur_frame = ur_frames
                                    .get(cur_ur_idx)
                                    .or_else(|| ur_frames.first())
                                    .cloned();
                                let display_payload = match fmt {
                                    PsbtExportFormat::Base64 => b64.clone(),
                                    PsbtExportFormat::Hex => exported_psbt_hex
                                        .read()
                                        .clone()
                                        .unwrap_or_else(|| b64.clone()),
                                    #[cfg(feature = "cashu")]
                                    PsbtExportFormat::UrQr => ur_frames.join("\n"),
                                };
                                let show_static_qr =
                                    !matches!(fmt, PsbtExportFormat::Base64 | PsbtExportFormat::Hex)
                                        || display_payload.len() <= 1400;
                                rsx! {
                                    div { class: "rounded-xl border border-amber-500/35 bg-amber-500/5 p-4 space-y-3",
                                        div { class: "flex flex-wrap items-center justify-between gap-2",
                                            div { class: "text-xs font-bold text-foreground",
                                                "Unsigned BIP-174 PSBT Ready for External Signer"
                                            }
                                            div { class: "flex flex-wrap items-center gap-1.5",
                                                button {
                                                    r#type: "button",
                                                    class: if fmt == PsbtExportFormat::Base64 {
                                                        "px-2 py-0.5 rounded-lg bg-primary text-primary-foreground text-[11px] font-mono cursor-pointer"
                                                    } else {
                                                        "px-2 py-0.5 rounded-lg border border-border bg-background text-[11px] font-mono text-foreground cursor-pointer"
                                                    },
                                                    onclick: move |_| psbt_export_format.set(PsbtExportFormat::Base64),
                                                    "Base64"
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: if fmt == PsbtExportFormat::Hex {
                                                        "px-2 py-0.5 rounded-lg bg-primary text-primary-foreground text-[11px] font-mono cursor-pointer"
                                                    } else {
                                                        "px-2 py-0.5 rounded-lg border border-border bg-background text-[11px] font-mono text-foreground cursor-pointer"
                                                    },
                                                    onclick: move |_| psbt_export_format.set(PsbtExportFormat::Hex),
                                                    "Hex"
                                                }
                                                {
                                                    #[cfg(feature = "cashu")]
                                                    {
                                                        if !ur_frames.is_empty() {
                                                            rsx! {
                                                                button {
                                                                    r#type: "button",
                                                                    class: if fmt == PsbtExportFormat::UrQr {
                                                                        "px-2 py-0.5 rounded-lg bg-primary text-primary-foreground text-[11px] font-mono cursor-pointer"
                                                                    } else {
                                                                        "px-2 py-0.5 rounded-lg border border-border bg-background text-[11px] font-mono text-foreground cursor-pointer"
                                                                    },
                                                                    onclick: move |_| psbt_export_format.set(PsbtExportFormat::UrQr),
                                                                    "BC-UR QR"
                                                                }
                                                            }
                                                        } else {
                                                            rsx! {}
                                                        }
                                                    }
                                                    #[cfg(not(feature = "cashu"))]
                                                    {
                                                        rsx! {}
                                                    }
                                                }
                                                CopyButton {
                                                    value: display_payload.clone(),
                                                    label: Some("Copy PSBT".to_string()),
                                                }
                                            }
                                        }
                                        {
                                            #[cfg(feature = "cashu")]
                                            let is_ur_mode = fmt == PsbtExportFormat::UrQr;
                                            #[cfg(not(feature = "cashu"))]
                                            let is_ur_mode = false;

                                            if is_ur_mode {
                                                #[cfg(feature = "cashu")]
                                                {
                                                    if let Some(ref frame) = cur_ur_frame {
                                                        let upper_frame = frame.to_ascii_uppercase();
                                                        let total_f = ur_frames.len();
                                                        let playing_now = *psbt_ur_playing.read();
                                                        rsx! {
                                                            div { class: "flex flex-col items-center gap-2",
                                                                div { class: "bg-white p-2.5 rounded-xl",
                                                                    QrCodeSvg {
                                                                        value: upper_frame,
                                                                        label: "Unsigned BIP-174 PSBT BC-UR QR".to_string(),
                                                                        class: "w-52 h-52".to_string(),
                                                                    }
                                                                }
                                                                div { class: "flex items-center gap-2 text-[11px] font-mono text-muted-foreground",
                                                                    span { "ur:crypto-psbt · Frame {cur_ur_idx + 1} / {total_f}" }
                                                                    if total_f > 1 {
                                                                        button {
                                                                            r#type: "button",
                                                                            class: "px-2 py-0.5 rounded border border-border bg-background text-foreground cursor-pointer",
                                                                            onclick: move |_| {
                                                                                let p = *psbt_ur_playing.peek();
                                                                                psbt_ur_playing.set(!p);
                                                                            },
                                                                            if playing_now { "Pause" } else { "Play" }
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    } else {
                                                        rsx! {}
                                                    }
                                                }
                                                #[cfg(not(feature = "cashu"))]
                                                {
                                                    rsx! {}
                                                }
                                            } else if show_static_qr {
                                                rsx! {
                                                    div { class: "flex justify-center",
                                                        div { class: "bg-white p-2.5 rounded-xl",
                                                            QrCodeSvg {
                                                                value: display_payload.clone(),
                                                                label: "Unsigned BIP-174 PSBT QR".to_string(),
                                                                class: "w-44 h-44".to_string(),
                                                            }
                                                        }
                                                    }
                                                }
                                            } else {
                                                rsx! {
                                                    p { class: "text-[11px] text-muted-foreground",
                                                        "PSBT is larger than a single static QR — switch to BC-UR QR for animated fountain frames or copy the text below."
                                                    }
                                                }
                                            }
                                        }
                                        textarea {
                                            readonly: true,
                                            rows: 3,
                                            value: "{display_payload}",
                                            class: "w-full rounded-xl border border-border bg-background p-2.5 text-[11px] font-mono text-foreground break-all",
                                        }
                                    }
                                }
                            }
                        }

                        // Import / Broadcast Signed PSBT panel (available in BOTH Funding Key BIP-84 and NIP-BC Taproot modes)
                        div { class: "pt-3 border-t border-border/60 space-y-2.5",
                            div { class: "flex flex-wrap items-center justify-between gap-2",
                                div { class: "flex items-center gap-2 text-xs font-bold text-foreground",
                                    UploadIcon { class: "w-3.5 h-3.5 text-orange-500".to_string() }
                                    "Import / Broadcast Signed PSBT (Hardware / Air-Gapped Signer)"
                                }
                                if is_funding_mode {
                                    button {
                                        r#type: "button",
                                        class: "text-[11px] font-medium text-primary hover:underline cursor-pointer",
                                        onclick: move |_| {
                                            let cur = *show_funding_psbt_import.peek();
                                            show_funding_psbt_import.set(!cur);
                                        },
                                        if *show_funding_psbt_import.read() { "Hide" } else { "Show" }
                                    }
                                }
                            }
                            if !is_funding_mode || *show_funding_psbt_import.read() {
                                textarea {
                                    rows: 3,
                                    aria_label: "Signed BIP-174 PSBT base64, hex, or ur:crypto-psbt frames",
                                    placeholder: "Paste signed BIP-174 PSBT (Base64 cHNidP8…, Hex 70736274ff…, or ur:crypto-psbt/…)",
                                    value: "{signed_psbt_input}",
                                    disabled: *psbt_broadcasting.read(),
                                    class: "w-full rounded-xl border border-border bg-background p-3 text-xs font-mono text-foreground placeholder:text-muted-foreground/60 focus:outline-none focus:ring-2 focus:ring-primary/40",
                                    oninput: move |evt| {
                                        signed_psbt_input.set(evt.value());
                                        psbt_error.set(None);
                                    },
                                }
                                {
                                    #[cfg(feature = "cashu")]
                                    {
                                        if let Some(ref prog) = *ur_import_progress.read() {
                                            rsx! {
                                                p { class: "text-[11px] font-mono text-amber-700 dark:text-amber-300", "{prog}" }
                                            }
                                        } else {
                                            rsx! {}
                                        }
                                    }
                                    #[cfg(not(feature = "cashu"))]
                                    {
                                        rsx! {}
                                    }
                                }
                                if let Some(ref err) = *psbt_error.read() {
                                    p { class: "text-xs text-destructive", "{err}" }
                                }
                                if let Some(ref ok) = *psbt_success.read() {
                                    p { class: "text-xs text-emerald-600 dark:text-emerald-400 break-all", "{ok}" }
                                }
                                div { class: "flex flex-wrap items-center gap-2",
                                    QrScanner {
                                        label: "Scan PSBT / UR QR".to_string(),
                                        on_scan: move |decoded: String| {
                                            psbt_error.set(None);
                                            let trimmed = decoded.trim().to_string();
                                            #[cfg(feature = "cashu")]
                                            if trimmed.to_ascii_lowercase().starts_with("ur:crypto-psbt/") {
                                                let mut buf = ur_import_buffer.peek().clone();
                                                buf.push(trimmed);
                                                let mut dec = nostrblue_protocol::nips::cashu_ur::PsbtUrDecoder::default();
                                                let mut valid = true;
                                                for part in &buf {
                                                    if let Err(e) = dec.receive(part) {
                                                        psbt_error.set(Some(e));
                                                        valid = false;
                                                        break;
                                                    }
                                                }
                                                if valid {
                                                    if dec.complete() {
                                                        match dec.psbt_bytes() {
                                                            Ok(Some(bytes)) => {
                                                                let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                                                                signed_psbt_input.set(b64);
                                                                ur_import_buffer.set(Vec::new());
                                                                ur_import_progress.set(Some("BC-UR crypto-psbt reassembled! Ready to broadcast.".to_string()));
                                                            }
                                                            Ok(None) => {
                                                                psbt_error.set(Some("BC-UR crypto-psbt returned empty payload.".to_string()));
                                                            }
                                                            Err(e) => psbt_error.set(Some(e)),
                                                        }
                                                    } else {
                                                        let resolved = dec.resolved_fragment_count().unwrap_or(0);
                                                        let total = dec.fragment_count();
                                                        ur_import_buffer.set(buf);
                                                        ur_import_progress.set(Some(format!(
                                                            "Scanned ur:crypto-psbt ({resolved}/{total} frames) — scan next frame…"
                                                        )));
                                                    }
                                                }
                                                return;
                                            }
                                            signed_psbt_input.set(trimmed);
                                        },
                                        on_error: move |err: String| {
                                            psbt_error.set(Some(err));
                                        },
                                    }
                                    button {
                                        r#type: "button",
                                        disabled: *psbt_broadcasting.read() || signed_psbt_input.read().trim().is_empty(),
                                        class: "px-4 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-semibold text-foreground transition cursor-pointer disabled:opacity-50",
                                        onclick: move |_| {
                                            let raw_input = signed_psbt_input.peek().clone();
                                            let normalized = match normalize_signed_psbt_input(&raw_input) {
                                                Ok(v) => v,
                                                Err(e) => {
                                                    psbt_error.set(Some(e));
                                                    return;
                                                }
                                            };
                                            psbt_broadcasting.set(true);
                                            psbt_error.set(None);
                                            psbt_success.set(None);
                                            #[cfg(feature = "cashu")]
                                            {
                                                ur_import_buffer.set(Vec::new());
                                                ur_import_progress.set(None);
                                            }
                                            spawn(async move {
                                                match btc::import_and_broadcast_signed_psbt(
                                                    normalized,
                                                    false,
                                                    None,
                                                )
                                                .await
                                                {
                                                    Ok(res) => {
                                                        signed_psbt_input.set(String::new());
                                                        psbt_success.set(Some(if res.ambiguous {
                                                            format!(
                                                                "Broadcast ambiguous for {}. Inputs stay locked until reconciled.",
                                                                res.txid
                                                            )
                                                        } else {
                                                            format!("Signed PSBT broadcast! TxID: {}", res.txid)
                                                        }));
                                                    }
                                                    Err(e) => psbt_error.set(Some(e)),
                                                }
                                                psbt_broadcasting.set(false);
                                            });
                                        },
                                        if *psbt_broadcasting.read() {
                                            "Verifying & Broadcasting…"
                                        } else {
                                            "Verify, Finalize & Broadcast Signed PSBT"
                                        }
                                    }
                                }
                            }
                        }
                    }
                },

                BtcWorkspaceTab::Utxos => rsx! {
                    section { class: "rounded-2xl border border-border bg-card p-5 space-y-4 shadow-xs",
                        div { class: "flex flex-wrap items-center justify-between gap-2",
                            div { class: "space-y-0.5",
                                h3 { class: "text-sm font-bold text-foreground", "UTXO Coin Control" }
                                p { class: "text-[11px] text-muted-foreground",
                                    "Freeze coins to exclude them from automatic coin selection, or label outputs privately in your encrypted vault."
                                }
                            }
                            label { class: "inline-flex items-center gap-1.5 text-xs text-muted-foreground cursor-pointer select-none",
                                input {
                                    r#type: "checkbox",
                                    checked: *show_all_modes_utxos.read(),
                                    onchange: move |evt| show_all_modes_utxos.set(evt.checked()),
                                }
                                "Show both sub-wallets"
                            }
                        }

                        if filtered_utxos.is_empty() {
                            div { class: "rounded-xl border border-dashed border-border bg-muted/30 p-6 text-center text-xs text-muted-foreground",
                                "No UTXOs found for this sub-wallet yet."
                            }
                        } else {
                            div { class: "space-y-2.5",
                                for u in filtered_utxos.iter() {
                                    {
                                        let outpoint = u.outpoint();
                                        let outpoint_freeze = outpoint.clone();
                                        let outpoint_edit = outpoint.clone();
                                        let outpoint_save = outpoint.clone();
                                        let outpoint_clear = outpoint.clone();
                                        let is_frozen = u.frozen;
                                        let is_locked = u.locked;
                                        let is_busy = utxo_busy.read().as_deref() == Some(outpoint.as_str());
                                        let is_editing = editing_utxo_outpoint.read().as_deref() == Some(outpoint.as_str());
                                        let current_label = u.label.clone().unwrap_or_default();
                                        let current_label_for_edit = current_label.clone();
                                        let value_sats = u.value_sats;
                                        let mode_badge = match u.mode {
                                            OnchainBtcWalletMode::FundingKey => "SegWit",
                                            OnchainBtcWalletMode::NipBc => "NIP-BC",
                                        };
                                        rsx! {
                                            div {
                                                key: "{outpoint}",
                                                class: "rounded-xl border border-border bg-background/70 p-3.5 space-y-2.5",
                                                div { class: "flex flex-wrap items-start justify-between gap-2",
                                                    div { class: "min-w-0 space-y-1",
                                                        div { class: "flex flex-wrap items-center gap-1.5",
                                                            span { class: "font-mono text-sm font-bold tabular-nums text-foreground",
                                                                if hide_balances { "••••" } else { "{format_sats_exact(value_sats)}" }
                                                            }
                                                            span { class: "px-1.5 py-0.5 rounded-full bg-muted text-muted-foreground text-[10px] font-semibold",
                                                                "{mode_badge}"
                                                            }
                                                            if u.confirmed {
                                                                span { class: "px-1.5 py-0.5 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 text-[10px] font-semibold",
                                                                    if let Some(h) = u.block_height {
                                                                        "Confirmed · #{h}"
                                                                    } else {
                                                                        "Confirmed"
                                                                    }
                                                                }
                                                            } else {
                                                                span { class: "px-1.5 py-0.5 rounded-full bg-amber-500/12 text-amber-700 dark:text-amber-300 text-[10px] font-semibold",
                                                                    "Unconfirmed"
                                                                }
                                                            }
                                                            if is_locked {
                                                                span { class: "px-1.5 py-0.5 rounded-full bg-orange-500/15 text-orange-700 dark:text-orange-300 text-[10px] font-semibold",
                                                                    "Spend-Locked"
                                                                }
                                                            }
                                                            if is_frozen {
                                                                span { class: "px-1.5 py-0.5 rounded-full bg-blue-500/15 text-blue-700 dark:text-blue-300 text-[10px] font-semibold",
                                                                    "Frozen"
                                                                }
                                                            }
                                                        }
                                                        div { class: "text-[11px] font-mono text-muted-foreground break-all",
                                                            "{truncate_middle(&outpoint, 16, 10)} · {truncate_middle(&u.address, 14, 10)}"
                                                        }
                                                        if !current_label.is_empty() && !is_editing {
                                                            div { class: "inline-flex items-center gap-1 text-[11px] text-foreground bg-muted/60 px-2 py-0.5 rounded-md",
                                                                TagIcon { class: "w-3 h-3 text-muted-foreground".to_string() }
                                                                "{current_label}"
                                                            }
                                                        }
                                                    }

                                                    div { class: "flex items-center gap-1.5 shrink-0",
                                                        button {
                                                            r#type: "button",
                                                            disabled: is_busy,
                                                            class: "px-2.5 py-1 rounded-lg border border-border bg-card hover:bg-accent text-[11px] font-medium text-foreground transition cursor-pointer disabled:opacity-50",
                                                            onclick: move |_| {
                                                                editing_utxo_outpoint.set(Some(outpoint_edit.clone()));
                                                                editing_utxo_label.set(current_label_for_edit.clone());
                                                            },
                                                            "Label"
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            disabled: is_busy || is_locked,
                                                            class: if is_frozen {
                                                                "px-2.5 py-1 rounded-lg border border-blue-500/40 bg-blue-500/10 text-blue-700 dark:text-blue-300 text-[11px] font-semibold transition cursor-pointer disabled:opacity-50"
                                                            } else {
                                                                "px-2.5 py-1 rounded-lg border border-border bg-card hover:bg-accent text-[11px] font-medium text-foreground transition cursor-pointer disabled:opacity-50"
                                                            },
                                                            onclick: move |_| {
                                                                let op = outpoint_freeze.clone();
                                                                let next_frozen = !is_frozen;
                                                                utxo_busy.set(Some(op.clone()));
                                                                spawn(async move {
                                                                    let _ = btc::set_utxo_frozen(op, next_frozen).await;
                                                                    utxo_busy.set(None);
                                                                });
                                                            },
                                                            if is_frozen { "Unfreeze" } else { "Freeze" }
                                                        }
                                                    }
                                                }

                                                if is_editing {
                                                    div { class: "flex flex-wrap items-center gap-2 pt-1",
                                                        input {
                                                            r#type: "text",
                                                            aria_label: "UTXO coin control label",
                                                            placeholder: "Add private UTXO label…",
                                                            value: "{editing_utxo_label}",
                                                            class: "flex-1 min-w-[160px] rounded-lg border border-border bg-background px-2.5 py-1.5 text-xs text-foreground focus:outline-none focus:ring-2 focus:ring-primary/40",
                                                            oninput: move |evt| editing_utxo_label.set(evt.value()),
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            class: "px-2.5 py-1.5 rounded-lg bg-primary text-primary-foreground text-xs font-semibold cursor-pointer",
                                                            onclick: move |_| {
                                                                let op = outpoint_save.clone();
                                                                let lbl = editing_utxo_label.peek().trim().to_string();
                                                                utxo_busy.set(Some(op.clone()));
                                                                editing_utxo_outpoint.set(None);
                                                                spawn(async move {
                                                                    let _ = btc::set_utxo_label(
                                                                        op,
                                                                        (!lbl.is_empty()).then_some(lbl),
                                                                    )
                                                                    .await;
                                                                    utxo_busy.set(None);
                                                                });
                                                            },
                                                            {tr("common.save")}
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            class: "px-2.5 py-1.5 rounded-lg border border-border bg-background hover:bg-accent text-xs text-muted-foreground cursor-pointer",
                                                            onclick: move |_| {
                                                                let op = outpoint_clear.clone();
                                                                utxo_busy.set(Some(op.clone()));
                                                                editing_utxo_outpoint.set(None);
                                                                spawn(async move {
                                                                    let _ = btc::set_utxo_label(op, None).await;
                                                                    utxo_busy.set(None);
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
                        }
                    }
                },

                BtcWorkspaceTab::Activity => rsx! {
                    section { class: "rounded-2xl border border-border bg-card p-5 space-y-4 shadow-xs",
                        div { class: "flex flex-wrap items-center justify-between gap-2",
                            h3 { class: "text-sm font-bold text-foreground", "On-Chain Activity" }
                            label { class: "inline-flex items-center gap-1.5 text-xs text-muted-foreground cursor-pointer select-none",
                                input {
                                    r#type: "checkbox",
                                    checked: *show_all_modes_txs.read(),
                                    onchange: move |evt| show_all_modes_txs.set(evt.checked()),
                                }
                                "Show both sub-wallets"
                            }
                        }

                        if filtered_txs.is_empty() {
                            div { class: "rounded-xl border border-dashed border-border bg-muted/30 p-6 text-center text-xs text-muted-foreground",
                                "No on-chain Bitcoin transactions recorded for this sub-wallet yet."
                            }
                        } else {
                            div { class: "space-y-2.5",
                                for tx in filtered_txs.iter() {
                                    {
                                        let tx_clone = tx.clone();
                                        let tx_key = format!("{}-{}", tx.txid, tx.mode.as_str());
                                        let dir_label = match tx.direction.as_str() {
                                            "incoming" => "Received",
                                            "self_transfer" => "Self-Transfer / Sweep",
                                            _ => "Sent",
                                        };
                                        let dir_cls = match tx.direction.as_str() {
                                            "incoming" => "bg-emerald-500/12 text-emerald-700 dark:text-emerald-300",
                                            "self_transfer" => "bg-blue-500/12 text-blue-700 dark:text-blue-300",
                                            _ => "bg-orange-500/12 text-orange-700 dark:text-orange-300",
                                        };
                                        let can_bump = !tx.confirmed
                                            && tx.is_rbf
                                            && tx.direction != "incoming"
                                            && btc::can_rbf_tx(&tx.txid);
                                        let amount_prefix = if tx.direction == "incoming" { "+" } else { "-" };
                                        rsx! {
                                            div {
                                                key: "{tx_key}",
                                                class: "rounded-xl border border-border bg-background/70 p-3.5 flex flex-wrap items-center justify-between gap-3",
                                                div { class: "min-w-0 space-y-1",
                                                    div { class: "flex flex-wrap items-center gap-1.5",
                                                        span { class: "px-2 py-0.5 rounded-full text-[10px] font-semibold {dir_cls}",
                                                            "{dir_label}"
                                                        }
                                                        if tx.confirmed {
                                                            span { class: "px-1.5 py-0.5 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 text-[10px] font-semibold",
                                                                if let Some(h) = tx.block_height {
                                                                    "Confirmed · #{h}"
                                                                } else {
                                                                    "Confirmed"
                                                                }
                                                            }
                                                        } else {
                                                            span { class: "inline-flex items-center gap-1 px-1.5 py-0.5 rounded-full bg-amber-500/12 text-amber-700 dark:text-amber-300 text-[10px] font-semibold",
                                                                ClockIcon { class: "w-3 h-3".to_string() }
                                                                "Unconfirmed"
                                                            }
                                                        }
                                                        if tx.ambiguous {
                                                            span { class: "inline-flex items-center gap-1 px-1.5 py-0.5 rounded-full bg-destructive/15 text-destructive text-[10px] font-semibold",
                                                                AlertTriangleIcon { class: "w-3 h-3".to_string() }
                                                                "Ambiguous Broadcast"
                                                            }
                                                        }
                                                    }
                                                    div { class: "text-[11px] font-mono text-muted-foreground break-all",
                                                        "{truncate_middle(&tx.txid, 14, 10)}"
                                                        if let Some(ts) = tx.timestamp {
                                                            " · {format_relative_timestamp(ts)}"
                                                        }
                                                    }
                                                }

                                                div { class: "flex items-center gap-3 shrink-0",
                                                    div { class: "text-end",
                                                        div { class: "font-mono text-sm font-bold tabular-nums text-foreground",
                                                            if hide_balances {
                                                                "••••"
                                                            } else {
                                                                "{amount_prefix}{format_sats_exact(tx.amount_sats)}"
                                                            }
                                                        }
                                                        if tx.fee_sats > 0 && !hide_balances {
                                                            div { class: "text-[10px] font-mono text-muted-foreground",
                                                                "Fee: {format_sats_exact(tx.fee_sats)}"
                                                            }
                                                        }
                                                    }

                                                    if can_bump {
                                                        button {
                                                            r#type: "button",
                                                            class: "px-2.5 py-1.5 rounded-lg bg-orange-500/15 hover:bg-orange-500/25 text-orange-700 dark:text-orange-300 border border-orange-500/30 text-[11px] font-semibold transition cursor-pointer",
                                                            onclick: move |_| {
                                                                let suggested = (fee_tiers.fast_sat_vb * 1.25).ceil().max(2.0);
                                                                rbf_new_rate_input.set(format!("{suggested:.1}"));
                                                                rbf_error.set(None);
                                                                rbf_target_tx.set(Some(tx_clone.clone()));
                                                                rbf_modal_open.set(true);
                                                            },
                                                            "RBF Bump Fee"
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
                },
            }

            // ── Mandatory Pre-Send Review Modal (`Modal`) ──
            {
                let review_plan_opt = active_review.read().clone();
                if let Some(plan) = review_plan_opt {
                    let prev = plan.preview.clone();
                    let is_sweep = plan.is_sweep;
                    let rbf_old_txid = plan.rbf_original_txid.clone();
                    let modal_title = if is_sweep {
                        "Confirm NIP-BC → Funding Key Sweep".to_string()
                    } else if rbf_old_txid.is_some() {
                        "Confirm RBF Fee Bump".to_string()
                    } else {
                        "Review On-Chain Bitcoin Transaction".to_string()
                    };
                    let fee_fiat = format_btc_fiat_reactive(prev.fee_sats);
                    let total_out_fiat = format_btc_fiat_reactive(prev.recipient_total_sats);
                    let mode_label = match prev.wallet_mode {
                        btc::WireWalletMode::FundingKeySegwit => "Funding Key · BIP-84 SegWit",
                        btc::WireWalletMode::NipBcTaproot => "NIP-BC · BIP-341 Taproot",
                    };
                    rsx! {
                        Modal {
                            open: review_modal_open,
                            title: Some(modal_title),
                            size: Some(ModalSize::Md),
                            dismissible: !*broadcasting.read(),
                            on_close: move |_| {
                                if !*broadcasting.peek() {
                                    review_modal_open.set(false);
                                }
                            },
                            div { class: "p-4 sm:p-5 space-y-4 text-xs",
                                // Wallet mode & inputs summary
                                div { class: "rounded-xl border border-border bg-muted/35 p-3.5 space-y-2",
                                    div { class: "flex items-center justify-between gap-2",
                                        span { class: "text-muted-foreground", "Source Wallet" }
                                        span { class: "font-semibold text-foreground", "{mode_label}" }
                                    }
                                    div { class: "flex items-center justify-between gap-2",
                                        span { class: "text-muted-foreground", "Selected Inputs" }
                                        span { class: "font-mono text-foreground",
                                            "{prev.selected_inputs.len()} UTXO(s) · {format_sats_exact(prev.total_input_sats)}"
                                        }
                                    }
                                }

                                // Recipient outputs breakdown
                                div { class: "rounded-xl border border-border bg-card p-3.5 space-y-2.5",
                                    div { class: "text-[11px] font-semibold uppercase tracking-wider text-muted-foreground",
                                        "Outputs"
                                    }
                                    for (idx, out) in prev.resolved_outputs.iter().enumerate() {
                                        div {
                                            key: "out-{idx}",
                                            class: "flex items-start justify-between gap-2",
                                            div { class: "min-w-0 space-y-0.5",
                                                div { class: "font-mono text-foreground break-all",
                                                    "{truncate_middle(&out.resolved_address, 16, 10)}"
                                                }
                                                if out.is_silent_payment {
                                                    span { class: "inline-block px-1.5 py-0.5 rounded bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 text-[10px] font-semibold",
                                                        "BIP-352 Silent Payment (derived P2TR)"
                                                    }
                                                }
                                            }
                                            span { class: "font-mono font-semibold text-foreground shrink-0",
                                                "{format_sats_exact(out.amount_sats)}"
                                            }
                                        }
                                    }
                                    if prev.change_sats > 0 {
                                        div { class: "pt-2 border-t border-border/60 flex items-start justify-between gap-2 text-muted-foreground",
                                            div { class: "min-w-0",
                                                span { "Change Output" }
                                                if let Some(ref chg_addr) = prev.change_address {
                                                    div { class: "font-mono text-[11px] break-all",
                                                        "{truncate_middle(chg_addr, 14, 10)}"
                                                    }
                                                }
                                            }
                                            span { class: "font-mono shrink-0",
                                                "{format_sats_exact(prev.change_sats)}"
                                            }
                                        }
                                    } else if prev.absorbed_dust_sats > 0 {
                                        div { class: "pt-2 border-t border-border/60 flex items-center justify-between gap-2 text-amber-700 dark:text-amber-300",
                                            span { "Sub-dust change absorbed into fee" }
                                            span { class: "font-mono", "{format_sats_exact(prev.absorbed_dust_sats)}" }
                                        }
                                    }
                                }

                                // Fee, vbytes & FEE_ABOVE_PREVIEW protection
                                div { class: "rounded-xl border border-border bg-card p-3.5 space-y-2",
                                    div { class: "flex items-center justify-between gap-2",
                                        span { class: "text-muted-foreground", "Transaction Size" }
                                        span { class: "font-mono text-foreground", "{prev.vbytes} vB" }
                                    }
                                    div { class: "flex items-center justify-between gap-2",
                                        span { class: "text-muted-foreground", "Effective Fee Rate" }
                                        span { class: "font-mono text-foreground", "{prev.effective_fee_rate:.2} sat/vB" }
                                    }
                                    div { class: "flex items-center justify-between gap-2",
                                        span { class: "text-muted-foreground", "Exact Network Fee" }
                                        span { class: "font-mono font-semibold text-foreground",
                                            "{format_sats_exact(prev.fee_sats)}"
                                            if let Some(ref ff) = fee_fiat {
                                                " (≈ {ff})"
                                            }
                                        }
                                    }
                                    div { class: "flex items-center justify-between gap-2",
                                        span { class: "text-muted-foreground", "BIP-125 RBF" }
                                        span { class: "font-medium text-foreground",
                                            if prev.is_rbf_enabled { "Enabled" } else { "Disabled" }
                                        }
                                    }
                                    div { class: "pt-2 border-t border-border/60 flex items-baseline justify-between gap-2 text-sm",
                                        span { class: "font-bold text-foreground", "Recipient Total" }
                                        div { class: "text-end",
                                            div { class: "font-mono font-bold text-foreground",
                                                "{format_sats_exact(prev.recipient_total_sats)}"
                                            }
                                            if let Some(ref tf) = total_out_fiat {
                                                div { class: "text-[11px] text-muted-foreground", "≈ {tf}" }
                                            }
                                        }
                                    }
                                }

                                // FEE_ABOVE_PREVIEW protection badge
                                div { class: "rounded-xl border border-emerald-500/30 bg-emerald-500/10 p-3 flex items-start gap-2 text-[11px] text-emerald-800 dark:text-emerald-200",
                                    ShieldIcon { class: "w-4 h-4 text-emerald-500 shrink-0 mt-0.5".to_string() }
                                    span {
                                        "Protected by FEE_ABOVE_PREVIEW: signing aborts automatically if final verified fee exceeds {format_sats_exact(prev.fee_sats)}."
                                    }
                                }

                                // Watch-only NIP-BC PSBT export inside modal (works regardless of whether
                                // opened from the Funding Key sweep banner or the NIP-BC tab!)
                                {
                                    let review_requires_watch_only_psbt = nipbc_is_watch_only
                                        && (is_sweep
                                            || prev.wallet_mode == btc::WireWalletMode::NipBcTaproot);
                                    if review_requires_watch_only_psbt {
                                        let fmt = *review_psbt_format.read();
                                        #[cfg(feature = "cashu")]
                                        let ur_frames = encode_psbt_b64_to_ur_frames(&prev.unsigned_psbt_base64)
                                            .unwrap_or_default();
                                        #[cfg(feature = "cashu")]
                                        let cur_ur_idx = (*review_ur_frame_idx.read())
                                            % ur_frames.len().max(1);
                                        let review_psbt_payload = match fmt {
                                            PsbtExportFormat::Base64 => prev.unsigned_psbt_base64.clone(),
                                            PsbtExportFormat::Hex => {
                                                btc::psbt_base64_to_hex(&prev.unsigned_psbt_base64)
                                                    .unwrap_or_else(|_| prev.unsigned_psbt_base64.clone())
                                            }
                                            #[cfg(feature = "cashu")]
                                            PsbtExportFormat::UrQr => ur_frames.join("\n"),
                                        };
                                        let show_static_qr = review_psbt_payload.len() <= 1400;
                                        rsx! {
                                            div { class: "rounded-xl border border-amber-500/35 bg-amber-500/10 p-3.5 space-y-2.5 text-[11px] text-amber-800 dark:text-amber-200",
                                                div { class: "flex flex-wrap items-center justify-between gap-2",
                                                    span { class: "font-semibold",
                                                        "Watch-Only NIP-BC Unsigned PSBT"
                                                    }
                                                    div { class: "flex flex-wrap items-center gap-1.5",
                                                        button {
                                                            r#type: "button",
                                                            class: if fmt == PsbtExportFormat::Base64 {
                                                                "px-2 py-0.5 rounded-lg bg-primary text-primary-foreground text-[11px] font-mono cursor-pointer"
                                                            } else {
                                                                "px-2 py-0.5 rounded-lg border border-border bg-background text-[11px] font-mono text-foreground cursor-pointer"
                                                            },
                                                            onclick: move |_| review_psbt_format.set(PsbtExportFormat::Base64),
                                                            "Base64"
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            class: if fmt == PsbtExportFormat::Hex {
                                                                "px-2 py-0.5 rounded-lg bg-primary text-primary-foreground text-[11px] font-mono cursor-pointer"
                                                            } else {
                                                                "px-2 py-0.5 rounded-lg border border-border bg-background text-[11px] font-mono text-foreground cursor-pointer"
                                                            },
                                                            onclick: move |_| review_psbt_format.set(PsbtExportFormat::Hex),
                                                            "Hex"
                                                        }
                                                        {
                                                            #[cfg(feature = "cashu")]
                                                            {
                                                                if !ur_frames.is_empty() {
                                                                    rsx! {
                                                                        button {
                                                                            r#type: "button",
                                                                            class: if fmt == PsbtExportFormat::UrQr {
                                                                                "px-2 py-0.5 rounded-lg bg-primary text-primary-foreground text-[11px] font-mono cursor-pointer"
                                                                            } else {
                                                                                "px-2 py-0.5 rounded-lg border border-border bg-background text-[11px] font-mono text-foreground cursor-pointer"
                                                                            },
                                                                            onclick: move |_| {
                                                                                review_ur_frame_idx.set(0);
                                                                                review_psbt_format.set(PsbtExportFormat::UrQr);
                                                                            },
                                                                            "BC-UR QR"
                                                                        }
                                                                    }
                                                                } else {
                                                                    rsx! {}
                                                                }
                                                            }
                                                            #[cfg(not(feature = "cashu"))]
                                                            {
                                                                rsx! {}
                                                            }
                                                        }
                                                        CopyButton {
                                                            value: review_psbt_payload.clone(),
                                                            label: Some("Copy Unsigned PSBT".to_string()),
                                                        }
                                                    }
                                                }
                                                p {
                                                    "Your active Nostr signer is watch-only for NIP-BC Taproot. Export this unsigned PSBT, sign it externally, and paste or scan the signed PSBT in the Send tab to broadcast."
                                                }
                                                {
                                                    #[cfg(feature = "cashu")]
                                                    let is_ur = fmt == PsbtExportFormat::UrQr;
                                                    #[cfg(not(feature = "cashu"))]
                                                    let is_ur = false;
                                                    if is_ur {
                                                        #[cfg(feature = "cashu")]
                                                        {
                                                            if let Some(frame) = ur_frames.get(cur_ur_idx) {
                                                                let total_f = ur_frames.len();
                                                                rsx! {
                                                                    div { class: "flex flex-col items-center gap-1.5",
                                                                        div { class: "bg-white p-2 rounded-xl",
                                                                            QrCodeSvg {
                                                                                value: frame.to_ascii_uppercase(),
                                                                                label: "Unsigned NIP-BC Sweep BC-UR PSBT QR".to_string(),
                                                                                class: "w-44 h-44".to_string(),
                                                                            }
                                                                        }
                                                                        span { class: "font-mono text-[10px]", "ur:crypto-psbt · Frame {cur_ur_idx + 1} / {total_f}" }
                                                                    }
                                                                }
                                                            } else {
                                                                rsx! {}
                                                            }
                                                        }
                                                        #[cfg(not(feature = "cashu"))]
                                                        {
                                                            rsx! {}
                                                        }
                                                    } else if show_static_qr {
                                                        rsx! {
                                                            div { class: "flex justify-center",
                                                                div { class: "bg-white p-2 rounded-xl",
                                                                    QrCodeSvg {
                                                                        value: review_psbt_payload.clone(),
                                                                        label: "Unsigned NIP-BC Sweep BIP-174 PSBT QR".to_string(),
                                                                        class: "w-40 h-40".to_string(),
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    } else {
                                                        rsx! {}
                                                    }
                                                }
                                                textarea {
                                                    readonly: true,
                                                    rows: 3,
                                                    value: "{review_psbt_payload}",
                                                    class: "w-full rounded-xl border border-border bg-background p-2 text-[10px] font-mono text-foreground break-all",
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: "px-3 py-1.5 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-semibold text-foreground cursor-pointer",
                                                    onclick: move |_| {
                                                        review_modal_open.set(false);
                                                        switch_tab.call(BtcWorkspaceTab::Send);
                                                        spawn(async move {
                                                            let _ = btc::set_active_mode(OnchainBtcWalletMode::NipBc).await;
                                                        });
                                                    },
                                                    "Go to NIP-BC Signed PSBT Broadcast →"
                                                }
                                            }
                                        }
                                    } else {
                                        rsx! {}
                                    }
                                }

                                div { class: "flex items-center justify-end gap-2 pt-1",
                                    button {
                                        r#type: "button",
                                        disabled: *broadcasting.read(),
                                        class: "px-4 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground cursor-pointer disabled:opacity-50",
                                        onclick: move |_| review_modal_open.set(false),
                                        "Cancel"
                                    }
                                    if !(nipbc_is_watch_only
                                        && (is_sweep
                                            || prev.wallet_mode == btc::WireWalletMode::NipBcTaproot))
                                    {
                                        button {
                                            r#type: "button",
                                            disabled: *broadcasting.read(),
                                            class: "px-4 py-2 rounded-xl bg-orange-500 hover:bg-orange-600 text-white text-xs font-semibold cursor-pointer disabled:opacity-50",
                                            onclick: move |_| {
                                                let plan_to_exec = active_review.peek().clone();
                                                let Some(plan_to_exec) = plan_to_exec else {
                                                    return;
                                                };
                                                broadcasting.set(true);
                                                send_error.set(None);
                                                send_success.set(None);
                                                spawn(async move {
                                                    let approved_fee = plan_to_exec.preview.fee_sats;
                                                    let res = if plan_to_exec.is_sweep {
                                                        btc::execute_sweep_nipbc_to_funding(
                                                            plan_to_exec.preview,
                                                        )
                                                        .await
                                                    } else if let Some(old_txid) =
                                                        plan_to_exec.rbf_original_txid
                                                    {
                                                        btc::execute_rbf_bump(
                                                            &old_txid,
                                                            plan_to_exec.preview,
                                                        )
                                                        .await
                                                    } else {
                                                        btc::sign_and_broadcast_preview(
                                                            plan_to_exec.preview,
                                                            Some(approved_fee),
                                                        )
                                                        .await
                                                    };
                                                    match res {
                                                        Ok(outcome) => {
                                                            review_modal_open.set(false);
                                                            active_review.set(None);
                                                            send_input.set(String::new());
                                                            send_amount_sats.set(None);
                                                            send_memo_hint.set(None);
                                                            send_success.set(Some(if outcome.ambiguous {
                                                                format!(
                                                                    "Broadcast ambiguous for {}. Spend locks remain active until reconciled.",
                                                                    outcome.txid
                                                                )
                                                            } else {
                                                                format!(
                                                                    "Transaction broadcast! TxID: {} (fee: {})",
                                                                    outcome.txid,
                                                                    format_sats_exact(outcome.fee_sats)
                                                                )
                                                            }));
                                                        }
                                                        Err(e) => {
                                                            review_modal_open.set(false);
                                                            send_error.set(Some(e));
                                                        }
                                                    }
                                                    broadcasting.set(false);
                                                });
                                            },
                                            if *broadcasting.read() {
                                                "Signing & Broadcasting…"
                                            } else {
                                                "Confirm & Broadcast"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                } else {
                    rsx! {}
                }
            }

            // ── Explicit Static-Address Warning Modal for NIP-A3 `kind:10133` ──
            if *nipa3_warning_modal_open.read() {
                {
                    let addr_to_publish = if is_funding_mode {
                        funding_addr.clone()
                    } else {
                        nipbc_addr.clone()
                    };
                    let addr_for_publish = addr_to_publish.clone();
                    let addr_missing = addr_to_publish.is_none();
                    rsx! {
                        Modal {
                            open: nipa3_warning_modal_open,
                            title: Some("Publish Static Bitcoin Address to NIP-A3 (kind:10133)?".to_string()),
                            size: Some(ModalSize::Sm),
                            dismissible: !*nipa3_publishing.read(),
                            on_close: move |_| {
                                if !*nipa3_publishing.peek() {
                                    nipa3_warning_modal_open.set(false);
                                }
                            },
                            div { class: "p-4 sm:p-5 space-y-4 text-xs",
                                div { class: "rounded-xl border border-amber-500/40 bg-amber-500/10 p-3 flex items-start gap-2 text-amber-800 dark:text-amber-200",
                                    AlertTriangleIcon { class: "w-4 h-4 text-amber-500 shrink-0 mt-0.5".to_string() }
                                    div { class: "space-y-1",
                                        div { class: "font-semibold",
                                            if is_funding_mode {
                                                "Static Funding Key Address Reuse Warning"
                                            } else {
                                                "Public Static Taproot Address"
                                            }
                                        }
                                        p {
                                            if is_funding_mode {
                                                "Publishing a single Funding Key SegWit (bc1q…) address to NIP-A3 causes multiple senders to pay the same address, reducing on-chain privacy and exposing its public key once spent. Consider rotating after spending, or using your NIP-BC Taproot address for public zaps."
                                            } else {
                                                "This publishes your deterministic NIP-BC Taproot (bc1p…) address in kind:10133 so external wallets can discover it alongside NIP-BC zaps."
                                            }
                                        }
                                    }
                                }
                                if let Some(ref addr) = addr_to_publish {
                                    div { class: "rounded-xl border border-border bg-muted/35 p-2.5 font-mono text-[11px] break-all text-foreground",
                                        "{addr}"
                                    }
                                }
                                div { class: "flex items-center justify-end gap-2",
                                    button {
                                        r#type: "button",
                                        disabled: *nipa3_publishing.read(),
                                        class: "px-3.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground cursor-pointer",
                                        onclick: move |_| nipa3_warning_modal_open.set(false),
                                        "Cancel"
                                    }
                                    button {
                                        r#type: "button",
                                        disabled: *nipa3_publishing.read() || addr_missing,
                                        class: "px-3.5 py-2 rounded-xl bg-orange-500 hover:bg-orange-600 text-white text-xs font-semibold cursor-pointer disabled:opacity-50",
                                        onclick: move |_| {
                                            let Some(addr) = addr_for_publish.clone() else {
                                                return;
                                            };
                                            nipa3_publishing.set(true);
                                            spawn(async move {
                                                match btc::publish_btc_address_to_nipa3(&addr).await {
                                                    Ok(()) => {
                                                        nipa3_status_msg.set(Some(
                                                            "Published static Bitcoin address to NIP-A3 (kind:10133)."
                                                                .to_string(),
                                                        ));
                                                        nipa3_warning_modal_open.set(false);
                                                    }
                                                    Err(e) => {
                                                        nipa3_status_msg.set(Some(format!("Publish failed: {e}")));
                                                        nipa3_warning_modal_open.set(false);
                                                    }
                                                }
                                                nipa3_publishing.set(false);
                                            });
                                        },
                                        if *nipa3_publishing.read() {
                                            "Publishing…"
                                        } else {
                                            "I Understand — Publish"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // ── RBF Bump Fee Modal ──
            {
                let rbf_tx_opt = rbf_target_tx.read().clone();
                if let Some(target_tx) = rbf_tx_opt {
                    let rbf_txid_display = truncate_middle(&target_tx.txid, 14, 10);
                    let rbf_fee_display = format_sats_exact(target_tx.fee_sats);
                    let rbf_txid_for_btn = target_tx.txid.clone();
                    rsx! {
                        Modal {
                            open: rbf_modal_open,
                            title: Some("Replace-By-Fee (BIP-125 RBF) Bump".to_string()),
                            size: Some(ModalSize::Sm),
                            dismissible: !*rbf_loading.read(),
                            on_close: move |_| {
                                if !*rbf_loading.peek() {
                                    rbf_modal_open.set(false);
                                }
                            },
                            div { class: "p-4 sm:p-5 space-y-4 text-xs",
                                div { class: "rounded-xl border border-border bg-muted/35 p-3 space-y-1",
                                    div { class: "text-muted-foreground", "Unconfirmed Transaction" }
                                    div { class: "font-mono text-foreground break-all",
                                        "{rbf_txid_display}"
                                    }
                                    div { class: "text-muted-foreground",
                                        "Current fee: {rbf_fee_display}"
                                    }
                                }

                                div { class: "space-y-1.5",
                                    label { class: "text-xs font-medium text-muted-foreground",
                                        "New Fee Rate (sat/vB, must strictly exceed original)"
                                    }
                                    input {
                                        r#type: "number",
                                        min: "2",
                                        step: "0.5",
                                        value: "{rbf_new_rate_input}",
                                        class: "w-full rounded-xl border border-border bg-background px-3 py-2 text-sm font-mono text-foreground focus:outline-none focus:ring-2 focus:ring-primary/40",
                                        oninput: move |evt| {
                                            rbf_new_rate_input.set(evt.value());
                                            rbf_error.set(None);
                                        },
                                    }
                                }

                                if let Some(ref err) = *rbf_error.read() {
                                    p { class: "text-xs text-destructive", "{err}" }
                                }

                                div { class: "flex items-center justify-end gap-2",
                                    button {
                                        r#type: "button",
                                        disabled: *rbf_loading.read(),
                                        class: "px-3.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground cursor-pointer",
                                        onclick: move |_| rbf_modal_open.set(false),
                                        "Cancel"
                                    }
                                    button {
                                        r#type: "button",
                                        disabled: *rbf_loading.read(),
                                        class: "px-3.5 py-2 rounded-xl bg-orange-500 hover:bg-orange-600 text-white text-xs font-semibold cursor-pointer disabled:opacity-50",
                                        onclick: move |_| {
                                            let Ok(rate) = rbf_new_rate_input.peek().trim().parse::<f64>() else {
                                                rbf_error.set(Some("Enter a valid numeric fee rate.".to_string()));
                                                return;
                                            };
                                            let txid = rbf_txid_for_btn.clone();
                                            rbf_loading.set(true);
                                            rbf_error.set(None);
                                            spawn(async move {
                                                match btc::preview_rbf_bump(&txid, rate).await {
                                                    Ok(preview) => {
                                                        rbf_modal_open.set(false);
                                                        active_review.set(Some(ActiveReviewPlan {
                                                            preview,
                                                            is_sweep: false,
                                                            rbf_original_txid: Some(txid),
                                                        }));
                                                        review_modal_open.set(true);
                                                    }
                                                    Err(e) => rbf_error.set(Some(e)),
                                                }
                                                rbf_loading.set(false);
                                            });
                                        },
                                        if *rbf_loading.read() { "Building…" } else { "Preview Fee Bump" }
                                    }
                                }
                            }
                        }
                    }
                } else {
                    rsx! {}
                }
            }

            // ── Explicit User-Confirmed Ambiguous Spend-Lock Release Modal ──
            {
                let target_txid_opt = release_lock_txid.read().clone();
                if *release_lock_modal_open.read()
                    && let Some(target_txid) = target_txid_opt
                {
                    let txid_display = truncate_middle(&target_txid, 14, 10);
                    let txid_for_release = target_txid.clone();
                    rsx! {
                        Modal {
                            open: release_lock_modal_open,
                            title: Some("Release Ambiguous Spend Lock?".to_string()),
                            size: Some(ModalSize::Sm),
                            dismissible: !*releasing_lock.read(),
                            on_close: move |_| {
                                if !*releasing_lock.peek() {
                                    release_lock_modal_open.set(false);
                                }
                            },
                            div { class: "p-4 sm:p-5 space-y-4 text-xs",
                                div { class: "rounded-xl border border-amber-500/40 bg-amber-500/10 p-3 flex items-start gap-2 text-amber-800 dark:text-amber-200",
                                    AlertTriangleIcon { class: "w-4 h-4 text-amber-500 shrink-0 mt-0.5".to_string() }
                                    div { class: "space-y-1",
                                        div { class: "font-semibold", "Double-Spend Safety Check" }
                                        p {
                                            "This probes Esplora (/tx/{txid_display}) to verify the transaction is NOT in the mempool (HTTP 404) and that your locked UTXOs remain unspent before unlocking them."
                                        }
                                    }
                                }
                                div { class: "rounded-xl border border-border bg-muted/35 p-2.5 font-mono text-[11px] break-all text-foreground",
                                    "{target_txid}"
                                }
                                if let Some(ref err) = *release_lock_error.read() {
                                    div { class: "rounded-xl border border-destructive/35 bg-destructive/10 p-2.5 text-xs text-destructive",
                                        "{err}"
                                    }
                                }
                                div { class: "flex items-center justify-end gap-2",
                                    button {
                                        r#type: "button",
                                        disabled: *releasing_lock.read(),
                                        class: "px-3.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground cursor-pointer disabled:opacity-50",
                                        onclick: move |_| release_lock_modal_open.set(false),
                                        "Cancel"
                                    }
                                    button {
                                        r#type: "button",
                                        disabled: *releasing_lock.read(),
                                        class: "px-3.5 py-2 rounded-xl bg-destructive hover:bg-destructive/90 text-destructive-foreground text-xs font-semibold cursor-pointer disabled:opacity-50",
                                        onclick: move |_| {
                                            let txid_val = txid_for_release.clone();
                                            releasing_lock.set(true);
                                            release_lock_error.set(None);
                                            spawn(async move {
                                                match btc::release_ambiguous_spend_lock(&txid_val).await {
                                                    Ok(()) => {
                                                        release_lock_modal_open.set(false);
                                                        release_lock_txid.set(None);
                                                        release_lock_notice.set(Some(
                                                            "Verified absent on Esplora (HTTP 404) and released spend lock.".to_string(),
                                                        ));
                                                    }
                                                    Err(e) => release_lock_error.set(Some(e)),
                                                }
                                                releasing_lock.set(false);
                                            });
                                        },
                                        if *releasing_lock.read() {
                                            "Checking Esplora…"
                                        } else {
                                            "Verify 404 & Release Lock"
                                        }
                                    }
                                }
                            }
                        }
                    }
                } else {
                    rsx! {}
                }
            }
        }
    }
}

#[cfg(test)]
mod psbt_ur_ui_tests {
    use super::*;

    #[test]
    fn normalize_signed_psbt_input_accepts_base64_and_rejects_empty() {
        assert!(normalize_signed_psbt_input("   ").is_err());
        assert_eq!(
            normalize_signed_psbt_input("  cHNidP8BAHECAAAA  ").unwrap(),
            "cHNidP8BAHECAAAA"
        );
    }

    #[cfg(feature = "cashu")]
    #[test]
    fn normalize_signed_psbt_input_reassembles_ur_crypto_psbt_frames() {
        let mut raw = vec![0x70, 0x73, 0x62, 0x74, 0xff];
        for i in 0u8..180 {
            raw.push(i.wrapping_mul(17));
        }
        let expected_b64 = base64::engine::general_purpose::STANDARD.encode(&raw);
        let frames = encode_psbt_b64_to_ur_frames(&expected_b64).expect("encode ur");
        let joined = frames.join("\n");
        let decoded_b64 = normalize_signed_psbt_input(&joined).expect("decode ur");
        assert_eq!(decoded_b64, expected_b64);
    }
}
