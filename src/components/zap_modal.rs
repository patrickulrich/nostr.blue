use crate::services::lnurl;
use crate::stores::nostr_client::get_client;
#[cfg(feature = "cashu")]
use crate::stores::cashu;
#[cfg(feature = "scruple")]
use crate::stores::scruple;
#[cfg(feature = "bch")]
use crate::stores::bch;
use crate::services::payments::asset::PaymentAsset;
use crate::components::LightningInvoicePanel;
use crate::platform::lightning;
use crate::stores::publish_queue::signing::sign_event_builder_with_signer;
use crate::stores::{nwc_store, settings_store, signer};
use crate::utils::nips::dip03::{self, ZapVisibility};
use dioxus::hooks::use_reactive;
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions, Toasts};
use nostr::prelude::{EventId, PublicKey, RelayUrl, Tag};
use std::time::Duration;
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::components::modal::{DialogDescription, DialogTitle};
use crate::components::{ZapVisibilitySelector, Modal};
use crate::components::modal::ModalSize;

const MAX_RELAYS: usize = 10;

/// Per-recipient settlement state for NIP-57 zap splits so retries never
/// double-pay `Paid` or `Ambiguous` legs.
#[derive(Clone, Debug, PartialEq, Eq)]
enum SplitLegStatus {
    /// Invoice generated and awaiting payment (manual QR or not yet attempted).
    Pending,
    /// Payment confirmed settled on `via`.
    Paid { via: String },
    /// Payment outcome is uncertain (e.g. transport timeout after send).
    /// MUST NEVER auto-retry; invoice remains hidden until the user explicitly
    /// confirms they checked their wallet.
    Ambiguous {
        reason: String,
        confirmed_manual_override: bool,
    },
    /// Definitive non-payment failure (safe to retry or pay manually).
    Failed { reason: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SplitInvoiceLeg {
    label: String,
    amount_sats: u64,
    invoice: String,
    status: SplitLegStatus,
}

/// Whether a split leg is safe to attempt/retry automatically.
/// Strictly returns `false` for `Paid` and `Ambiguous` legs to prevent double-payment.
fn split_leg_eligible_for_retry(status: &SplitLegStatus) -> bool {
    matches!(status, SplitLegStatus::Pending | SplitLegStatus::Failed { .. })
}

/// Whether the zap split / forwarding disclosure banner should be displayed.
/// Surfaces both multi-recipient splits (`len >= 2`), LN-address-only splits,
/// AND single-recipient zap forwarding where the sole `zap` tag targets a
/// different pubkey than the note author.
fn should_show_zap_split_recipients_banner(
    recipients: &[nostrblue_protocol::zap_splits::ZapSplitRecipient],
    author_pubkey: &str,
) -> bool {
    if recipients.len() >= 2 {
        return true;
    }
    recipients.first().is_some_and(|r| match r.pubkey_hex.as_deref() {
        Some(pk) => !pk.eq_ignore_ascii_case(author_pubkey.trim()),
        None => true,
    })
}

#[cfg(test)]
fn should_show_zap_split_banner(
    splits: &[nostrblue_protocol::zap_splits::ZapSplit],
    author_pubkey: &str,
) -> bool {
    let lifted: Vec<nostrblue_protocol::zap_splits::ZapSplitRecipient> = splits
        .iter()
        .map(nostrblue_protocol::zap_splits::ZapSplitRecipient::from_zap_split)
        .collect();
    should_show_zap_split_recipients_banner(&lifted, author_pubkey)
}

/// Execute a single split-leg BOLT11 payment honoring an optional explicit
/// per-zap wallet override (`forced_rail`).
async fn pay_split_leg_with_preference(
    pr: &str,
    share_sats: u64,
    forced_rail: Option<&str>,
) -> SplitLegStatus {
    use crate::services::payments::coordinator::{self, CoordinatorPayOutcome, PaymentTarget};
    use crate::services::payments::rails::lightning_dispatch::{
        pay_bolt11_by_priority, InstantLightningOutcome,
    };
    use nostrblue_protocol::wallet_keys::{find_rail_spec, rail_ids};

    if let Some(rail_id) = forced_rail {
        if rail_id == rail_ids::EXTERNAL_QR {
            return SplitLegStatus::Pending;
        }
        if rail_id == rail_ids::CASHU_DIRECT {
            return SplitLegStatus::Failed {
                reason: "Direct Cashu nutzaps do not support zap splits; select a Lightning provider or pay the invoice manually.".to_string(),
            };
        }
        let label = find_rail_spec(rail_id)
            .map(|s| s.short_label)
            .unwrap_or(rail_id);
        let target = PaymentTarget {
            amount_sats: share_sats,
            bolt11: Some(pr.to_string()),
            ..Default::default()
        };
        return match coordinator::pay_via_rail(rail_id, &target, None).await {
            CoordinatorPayOutcome::Paid { .. } => SplitLegStatus::Paid {
                via: label.to_string(),
            },
            CoordinatorPayOutcome::Ambiguous { reason, .. } => SplitLegStatus::Ambiguous {
                reason,
                confirmed_manual_override: false,
            },
            CoordinatorPayOutcome::Failed { reason, .. } => SplitLegStatus::Failed { reason },
        };
    }

    match pay_bolt11_by_priority(pr, share_sats, true).await {
        InstantLightningOutcome::Paid { rail_label, .. } => SplitLegStatus::Paid {
            via: rail_label.to_string(),
        },
        InstantLightningOutcome::Ambiguous { reason, .. } => SplitLegStatus::Ambiguous {
            reason,
            confirmed_manual_override: false,
        },
        InstantLightningOutcome::NoReadyRail => SplitLegStatus::Pending,
        InstantLightningOutcome::AllFailed(errs) => {
            let reason = if errs.is_empty() {
                "Lightning payment failed".to_string()
            } else {
                errs.into_iter()
                    .map(|(rail, msg)| format!("{rail}: {msg}"))
                    .collect::<Vec<_>>()
                    .join("; ")
            };
            SplitLegStatus::Failed { reason }
        }
    }
}

async fn collect_zap_relays(relay_hints: Option<&Vec<String>>) -> Vec<RelayUrl> {
    let mut relays = Vec::new();
    for relay in relay_hints
        .into_iter()
        .flat_map(|relay_hints| relay_hints.iter())
        .filter_map(|relay| RelayUrl::parse(relay).ok())
    {
        if relays.iter().all(|existing| existing != &relay) {
            relays.push(relay);
        }
    }

    if relays.is_empty()
        && let Some(client) = get_client() {
            for relay in client.relays().await.into_keys() {
                if relays.iter().all(|existing| existing != &relay) {
                    relays.push(relay);
                }
            }
        }

    relays.truncate(MAX_RELAYS);
    relays
}

/// Re-check the zap invoice against what the user approved right before any
/// money moves: mainnet, unexpired, exactly `amount_msats`, and — for NIP-57
/// zaps — bound by its description hash to the zap request the signer produced.
/// For `ZapVisibility::NonZap` (`zap_request_json: None`), verifies exact msats,
/// mainnet currency, and expiry without requiring a NIP-57 description hash.
fn check_zap_invoice(
    pr: &str,
    amount_msats: u64,
    zap_request_json: Option<&str>,
) -> Result<(), String> {
    let expectation = match zap_request_json {
        Some(json) => crate::utils::bolt11::InvoiceExpectation::for_zap(amount_msats, json),
        None => crate::utils::bolt11::InvoiceExpectation::for_msats(amount_msats)?,
    };
    crate::utils::bolt11::validate_invoice(pr, expectation).map(|_| ())
}

/// The toast for a zap that went through `via`.
fn zap_sent(toast: &Toasts, via: &str) {
    toast.success(
        "Zap sent!".to_string(),
        ToastOptions::new()
            .description(format!("Zap successfully sent via {via}"))
            .duration(Duration::from_secs(2))
            .permanent(false),
    );
}

enum NwcZapResult {
    Paid,
    Failed,
    Ambiguous(String),
    Refused(String),
}

/// Pay with the connected Nostr wallet, after checking the invoice once more
/// at the pay site.
async fn zap_with_nwc(
    invoice: &str,
    amount_msats: u64,
    zap_request_json: Option<&str>,
    toast: Toasts,
    mut loading: Signal<bool>,
) -> NwcZapResult {
    if let Err(e) = check_zap_invoice(invoice, amount_msats, zap_request_json) {
        return NwcZapResult::Refused(e);
    }
    match nwc_store::pay_invoice_verified(invoice.to_string()).await {
        nwc_store::NwcPayOutcome::Paid { .. } => {
            log::info!("NWC payment successful");
            loading.set(false);
            zap_sent(&toast, "Nostr Wallet Connect");
            NwcZapResult::Paid
        }
        nwc_store::NwcPayOutcome::Ambiguous(msg) => {
            loading.set(false);
            NwcZapResult::Ambiguous(msg)
        }
        nwc_store::NwcPayOutcome::Failed(e) => {
            log::warn!("NWC payment failed (safe to fall back): {}", e);
            NwcZapResult::Failed
        }
    }
}

/// Clamp a requested satoshi zap amount into optional `[min, max]` bounds,
/// ensuring at least 1 sat when `min` is unset or 0.
pub(crate) fn clamp_zap_amount(requested: u64, min: Option<u64>, max: Option<u64>) -> u64 {
    let floor = min.unwrap_or(1).max(1);
    let mut amt = requested.max(floor);
    if let Some(ceiling) = max
        && ceiling >= floor {
            amt = amt.min(ceiling);
        }
    amt
}

/// Conservative dust floor for multi-recipient NIP-BC on-chain BTC zap splits (sats).
pub(crate) const ONCHAIN_SPLIT_DUST_FLOOR_SATS: u64 = 546;
/// Minimum single-output P2TR dust floor (330 sats per Bitcoin Core Taproot policy).
pub(crate) const ONCHAIN_SINGLE_DUST_FLOOR_SATS: u64 =
    nostrblue_protocol::nips::nip_bc::DUST_P2TR_SATS;

/// Deterministic NIP-BC on-chain Taproot output for a single recipient or split leg.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OnchainSplitOutput {
    pub recipient_pubkey: String,
    pub taproot_address: String,
    pub amount_sats: u64,
}

#[cfg(feature = "btc")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OnchainFeeTierChoice {
    Slow,
    Normal,
    Fast,
    Custom,
}

/// Compute validated `(recipient_pubkey, bc1p_taproot_address, amount_sats)` outputs
/// for an on-chain BTC NIP-BC zap.
///
/// - When `split_recipients` contains pubkey-bearing zap split entries, computes
///   largest-remainder satoshi allocations across those pubkey recipients, derives
///   each recipient's deterministic `bc1p…` Taproot address, and enforces the
///   conservative [`ONCHAIN_SPLIT_DUST_FLOOR_SATS`] (`546` sat) dust floor on
///   every split leg.
/// - Otherwise emits a single output to `fallback_recipient_pubkey` enforcing
///   [`ONCHAIN_SINGLE_DUST_FLOOR_SATS`] (`330` sats).
#[allow(dead_code)]
pub(crate) fn compute_onchain_zap_outputs(
    split_recipients: &[nostrblue_protocol::zap_splits::ZapSplitRecipient],
    fallback_recipient_pubkey: &str,
    total_amount_sats: u64,
) -> Result<Vec<OnchainSplitOutput>, String> {
    let pubkey_splits: Vec<nostrblue_protocol::zap_splits::ZapSplitRecipient> = split_recipients
        .iter()
        .filter(|r| r.pubkey_hex.is_some())
        .cloned()
        .collect();

    if !pubkey_splits.is_empty() {
        let allocs = nostrblue_protocol::zap_splits::compute_zap_split_recipient_allocations(
            &pubkey_splits,
            total_amount_sats,
        );
        let mut outputs = Vec::with_capacity(allocs.len());
        let mut below_dust = 0usize;
        for alloc in allocs {
            let Some(pk) = alloc.recipient.pubkey_hex else {
                continue;
            };
            if alloc.amount_sats < ONCHAIN_SPLIT_DUST_FLOOR_SATS {
                below_dust += 1;
                continue;
            }
            let addr = nostrblue_protocol::nips::nip_bc::derive_nostr_taproot_address(&pk)
                .map_err(|e| format!("Invalid split recipient pubkey: {e}"))?;
            outputs.push(OnchainSplitOutput {
                recipient_pubkey: pk.to_ascii_lowercase(),
                taproot_address: addr,
                amount_sats: alloc.amount_sats,
            });
        }
        if below_dust > 0 {
            return Err(format!(
                "Every on-chain zap split output must be at least {ONCHAIN_SPLIT_DUST_FLOOR_SATS} sats ({below_dust} recipient(s) below dust floor). Increase total amount."
            ));
        }
        if outputs.is_empty() {
            return Err(format!(
                "Total amount must allocate at least {ONCHAIN_SPLIT_DUST_FLOOR_SATS} sats per split recipient"
            ));
        }
        return Ok(outputs);
    }

    if total_amount_sats < ONCHAIN_SINGLE_DUST_FLOOR_SATS {
        return Err(format!(
            "On-chain Taproot zap must be at least {ONCHAIN_SINGLE_DUST_FLOOR_SATS} sats"
        ));
    }
    let addr = nostrblue_protocol::nips::nip_bc::derive_nostr_taproot_address(fallback_recipient_pubkey)
        .map_err(|e| format!("Cannot derive recipient NIP-BC Taproot address: {e}"))?;
    Ok(vec![OnchainSplitOutput {
        recipient_pubkey: fallback_recipient_pubkey.trim().to_ascii_lowercase(),
        taproot_address: addr,
        amount_sats: total_amount_sats,
    }])
}

/// Validate a zap amount in satoshis against optional `[min, max]` bounds.
pub(crate) fn validate_zap_amount(
    amount: u64,
    min: Option<u64>,
    max: Option<u64>,
) -> Result<(), String> {
    if amount == 0 {
        return Err("Zap amount must be at least 1 sat".to_string());
    }
    if let Some(floor) = min
        && amount < floor {
            return Err(format!("Amount must be at least {floor} sats"));
        }
    if let Some(ceiling) = max
        && amount > ceiling {
            return Err(format!("Amount must be at most {ceiling} sats"));
        }
    Ok(())
}

#[derive(Props, Clone, PartialEq)]
pub struct ZapModalProps {
    pub recipient_pubkey: String,
    pub recipient_name: String,
    pub lud16: Option<String>,
    pub lud06: Option<String>,
    pub event_id: Option<String>,
    #[props(default)]
    pub initial_amount: Option<u64>,
    #[props(default)]
    pub relay_hints: Option<Vec<String>>,
    /// Extra tags attached to the outer kind-9734 zap request across all
    /// visibilities (e.g. `["poll_option", "0"]` for kind-6969 zap polls).
    #[props(default)]
    pub extra_tags: Vec<Tag>,
    /// Optional inclusive minimum satoshi amount enforced by the modal.
    #[props(default)]
    pub min_amount: Option<u64>,
    /// Optional inclusive maximum satoshi amount enforced by the modal.
    #[props(default)]
    pub max_amount: Option<u64>,
    /// When `true`, forces NIP-57 Lightning zaps only — suppresses Cashu
    /// nutzaps and generic NIP-A3 chips so verifiable kind-9735 receipts are
    /// always produced.
    #[props(default = false)]
    pub lightning_only: bool,
    /// Optional subtitle shown beneath the modal title (e.g. chosen poll option).
    #[props(default)]
    pub subtitle: Option<String>,
    /// Optional NIP-57 zap splits parsed from the target event's `zap` tags.
    #[props(default)]
    pub zap_splits: Vec<nostrblue_protocol::zap_splits::ZapSplit>,
    /// Optional extended zap split recipients (including LN-address-only and
    /// NIP-A3 Lightning fallback splits). When empty, falls back to `zap_splits`.
    #[props(default)]
    pub zap_split_recipients: Vec<nostrblue_protocol::zap_splits::ZapSplitRecipient>,
    /// Optional ZapRaiser goal in satoshis parsed from the target event's `zapraiser` tag.
    #[props(default)]
    pub zapraiser_target_sats: Option<u64>,
    /// Current satoshis raised toward the ZapRaiser goal.
    #[props(default = 0)]
    pub zapraiser_raised_sats: u64,
    /// Optional NIP-33 coordinate (`kind:pubkey:d-tag`) for addressable targets (e.g. articles).
    #[props(default)]
    pub target_coordinate: Option<String>,
    /// Optional target Nostr event kind (forwarded in `k` tag for Scruple & BCH Tips).
    #[props(default)]
    pub target_kind: Option<u16>,
    /// Optional asset tab to focus immediately on open (e.g. clicking an emerald BCH chip).
    #[props(default)]
    pub initial_asset: Option<PaymentAsset>,
    /// Optional initial zap visibility mode (e.g. `Some(ZapVisibility::NonZap)` for DM tips).
    /// When `None`, defaults to `SETTINGS.peek().payments.default_zap_visibility`.
    #[props(default)]
    pub initial_visibility: Option<ZapVisibility>,
    /// Optional callback invoked after payment completes (before closing).
    #[props(default)]
    pub on_success: Option<EventHandler<()>>,
    pub on_close: EventHandler<()>,
}
#[component]
pub fn ZapModal(props: ZapModalProps) -> Element {
    let on_close = props.on_close;
    rsx! {
        crate::components::PrivacyLockGate {
            scope: crate::stores::privacy_lock::LockScope::Wallet,
            label: Some("Zap".to_string()),
            on_cancel: Some(on_close),
            {
                #[cfg(any(
                    feature = "cashu",
                    feature = "scruple",
                    feature = "bch",
                    feature = "spark"
                ))]
                {
                    rsx! { crate::routes::wallets_split::ZapModalLazy { inner: props } }
                }
                #[cfg(not(any(
                    feature = "cashu",
                    feature = "scruple",
                    feature = "bch",
                    feature = "spark"
                )))]
                {
                    rsx! { ZapModalInner { inner: props } }
                }
            }
        }
    }
}

#[component]
pub(crate) fn ZapModalInner(inner: ZapModalProps) -> Element {
    let props = inner;
    let open = use_signal(|| true);
    let initial_presets = crate::services::payments::quick_zap::current_zap_presets();
    let default_first_preset = crate::services::payments::quick_zap::default_quick_zap_amount();
    let initial_amount = clamp_zap_amount(
        props.initial_amount.unwrap_or(default_first_preset),
        props.min_amount,
        props.max_amount,
    );
    let initial_custom_amount = if initial_presets.contains(&initial_amount) {
        String::new()
    } else {
        initial_amount.to_string()
    };
    let mut zap_amount = use_signal(|| initial_amount);
    let mut custom_amount = use_signal(|| initial_custom_amount.clone());
    // NIP-A3 payment targets: generic methods render a QR/copy panel in
    // place of the zap form when selected.
    let payto_targets = crate::hooks::use_payto_targets(&props.recipient_pubkey);
    let mut selected_payto = use_signal(|| None::<crate::utils::nips::nipa3::PayToTarget>);
    let mut zap_message = use_signal(String::new);
    let default_visibility = props.initial_visibility.unwrap_or_else(|| {
        let pref = crate::services::payments::quick_zap::default_zap_visibility();
        if props.lightning_only && pref == ZapVisibility::NonZap {
            ZapVisibility::Public
        } else {
            pref
        }
    });
    let zap_visibility = use_signal(|| default_visibility);
    let mut loading = use_signal(|| false);
    let mut lightning_ambiguous_locked = use_signal(|| false);
    let mut bolt12_ambiguous_locked = use_signal(|| false);
    #[cfg(feature = "btc")]
    let mut onchain_ambiguous_locked = use_signal(|| false);
    let mut error_msg = use_signal(|| None::<String>);
    let mut invoice = use_signal(|| None::<String>);
    let mut split_invoices = use_signal(Vec::<SplitInvoiceLeg>::new);
    let mut retrying_splits = use_signal(|| false);
    // Optional per-zap wallet override (`None` = use user's enabled rails in priority order).
    let mut selected_wallet_override = use_signal(|| None::<String>);
    let webln_available = lightning::webln_available();
    let toast = consume_toast();
    #[cfg(feature = "cashu")]
    let mut nutzap_mint = use_signal(|| None::<cashu::NutzapMint>);
    #[cfg(feature = "cashu")]
    let mut checking_nutzap = use_signal(|| false);
    #[cfg(feature = "cashu")]
    let nutzap_request_version = use_stale_guard();
    #[cfg(feature = "scruple")]
    let mut scruple_tip_config =
        use_signal(|| None::<nostrblue_protocol::scruple_tips::ScrupleTipConfig>);
    #[cfg(feature = "scruple")]
    let scruple_config_guard = use_stale_guard();
    #[cfg(feature = "scruple")]
    let mut scruple_mode = use_signal(|| false);
    #[cfg(feature = "scruple")]
    let mut scruple_amount_grains = use_signal(|| 100_000u64);
    #[cfg(feature = "scruple")]
    let mut scruple_custom_input = use_signal(String::new);
    #[cfg(feature = "scruple")]
    let mut scruple_in_xsl = use_signal(|| false);
    #[cfg(feature = "scruple")]
    let mut scruple_anonymous = use_signal(|| false);
    #[cfg(feature = "scruple")]
    let mut scruple_sending = use_signal(|| false);
    #[cfg(feature = "scruple")]
    let mut scruple_joining_mint = use_signal(|| false);
    // `None` = auto (prefer eCash if configured, else L1); `Some(true)` = eCash Tip; `Some(false)` = L1 On-Chain.
    #[cfg(feature = "scruple")]
    let mut scruple_rail_choice = use_signal(|| None::<bool>);
    #[cfg(feature = "scruple")]
    let mut scruple_error = use_signal(|| None::<String>);
    #[cfg(feature = "scruple")]
    use_effect(move || {
        if *scruple_mode.read() {
            scruple::prover::warmup();
        }
    });
    // NIP-B1 BOLT12 (`kind:10058` / `kind:9736`) offer state (works across all builds incl. playstore).
    let initial_cached_bolt12: Vec<String> = crate::stores::bolt12_store::peek_cached_bolt12_offers(
        &props.recipient_pubkey,
    )
    .unwrap_or_default()
    .into_iter()
    .filter(|o| nostrblue_protocol::nips::bolt12::decode_mainnet_bolt12_offer(o).is_ok())
    .collect();
    let has_no_initial_lightning = props.lud16.is_none()
        && props.lud06.is_none()
        && props.zap_splits.is_empty()
        && props.zap_split_recipients.is_empty();
    let initial_bolt12_active = !props.lightning_only
        && props.initial_asset.is_none()
        && has_no_initial_lightning
        && !initial_cached_bolt12.is_empty();
    let initial_bch_only_active = !props.lightning_only
        && props.initial_asset.is_none()
        && has_no_initial_lightning
        && initial_cached_bolt12.is_empty()
        && {
            #[cfg(feature = "bch")]
            {
                bch::peek_recipient_info(&props.recipient_pubkey)
                    .and_then(|i| i.primary_address().map(str::to_string))
                    .or_else(|| {
                        crate::stores::profiles::get_cached_profile(&props.recipient_pubkey)
                            .and_then(|p| p.bch_address)
                    })
                    .is_some()
            }
            #[cfg(not(feature = "bch"))]
            {
                crate::stores::profiles::get_cached_profile(&props.recipient_pubkey)
                    .and_then(|p| p.bch_address)
                    .is_some()
            }
        };
    let mut user_selected_tab = use_signal(|| false);
    let mut bch_mode = use_signal(move || {
        (!props.lightning_only && props.initial_asset == Some(PaymentAsset::BchSats))
            || initial_bch_only_active
    });
    let mut bch_amount_sats = use_signal(|| 5_000u64);
    let mut bch_custom_input = use_signal(String::new);
    let mut bch_custom_error = use_signal(|| None::<String>);
    let mut bch_in_bch = use_signal(|| false);
    #[cfg(feature = "bch")]
    let mut bch_recipient_info = use_signal(|| None::<bch::BchRecipientInfo>);
    #[cfg(feature = "bch")]
    let bch_addr_guard = use_stale_guard();
    #[cfg(feature = "bch")]
    let mut bch_loading_addr = use_signal(|| false);
    #[cfg(feature = "bch")]
    let mut bch_anonymous = use_signal(|| false);
    #[cfg(feature = "bch")]
    let mut bch_sending = use_signal(|| false);
    #[cfg(feature = "bch")]
    let mut bch_error = use_signal(|| None::<String>);
    #[cfg(feature = "bch")]
    let mut bch_fee_estimate = use_signal(|| None::<nostrblue_protocol::bch_types::BchFeeEstimate>);
    #[cfg(feature = "bch")]
    let mut bch_fee_insufficient = use_signal(|| false);
    #[cfg(feature = "bch")]
    let bch_fee_guard = use_stale_guard();

    let mut bolt12_offers = use_signal(move || initial_cached_bolt12);
    let mut selected_bolt12_idx = use_signal(|| 0usize);
    let mut bolt12_mode = use_signal(move || initial_bolt12_active);
    let mut bolt12_anonymous = use_signal(|| false);
    let mut bolt12_sending = use_signal(|| false);
    let mut bolt12_error = use_signal(|| None::<String>);
    let mut bolt12_notice = use_signal(|| None::<String>);
    let bolt12_fetch_guard = use_stale_guard();

    // NIP-BC On-Chain BTC (`kind:8333`) state.
    let mut onchain_btc_mode = use_signal(|| false);
    let recipient_taproot_addr =
        nostrblue_protocol::nips::nip_bc::derive_nostr_taproot_address(&props.recipient_pubkey).ok();
    #[cfg(feature = "btc")]
    let mut onchain_wallet_mode = use_signal(|| settings_store::OnchainBtcWalletMode::FundingKey);
    #[cfg(feature = "btc")]
    let mut onchain_amount_sats = use_signal(|| {
        clamp_zap_amount(
            props.initial_amount.unwrap_or(5_000),
            Some(ONCHAIN_SINGLE_DUST_FLOOR_SATS),
            props.max_amount,
        )
    });
    #[cfg(feature = "btc")]
    let mut onchain_custom_amount = use_signal(String::new);
    #[cfg(feature = "btc")]
    let mut onchain_fee_tiers = use_signal(nostrblue_core::lifecycle::BtcFeeTiers::default);
    #[cfg(feature = "btc")]
    let mut onchain_fee_choice = use_signal(|| OnchainFeeTierChoice::Normal);
    #[cfg(feature = "btc")]
    let mut onchain_custom_fee_rate = use_signal(|| "6.0".to_string());
    #[cfg(feature = "btc")]
    let onchain_fee_guard = use_stale_guard();
    #[cfg(feature = "btc")]
    let mut onchain_preview =
        use_signal(|| None::<nostrblue_core::lifecycle::BtcOnChainSendPreview>);
    #[cfg(feature = "btc")]
    let mut onchain_previewing = use_signal(|| false);
    #[cfg(feature = "btc")]
    let mut onchain_sending = use_signal(|| false);
    #[cfg(feature = "btc")]
    let mut onchain_error = use_signal(|| None::<String>);

    // Fetch recipient's NIP-B1 `kind:10058` mainnet BOLT12 offers on modal open.
    {
        let recipient_pubkey = props.recipient_pubkey.clone();
        let lightning_only = props.lightning_only;
        let initial_asset_is_none = props.initial_asset.is_none();
        use_effect(use_reactive!(|recipient_pubkey, lightning_only| {
            let ver = bolt12_fetch_guard.bump();
            if lightning_only {
                bolt12_offers.set(Vec::new());
                bolt12_mode.set(false);
                return;
            }
            let pk = recipient_pubkey.clone();
            spawn(async move {
                let fetched: Vec<String> =
                    crate::stores::bolt12_store::fetch_recipient_bolt12_offers(&pk)
                        .await
                        .into_iter()
                        .filter(|o| {
                            nostrblue_protocol::nips::bolt12::decode_mainnet_bolt12_offer(o).is_ok()
                        })
                        .collect();
                if bolt12_fetch_guard.current() != ver {
                    return;
                }
                let has_fetched = !fetched.is_empty();
                bolt12_offers.set(fetched);
                selected_bolt12_idx.set(0);
                let user_picked = *user_selected_tab.peek();
                let on_default_empty_ln = {
                    let b12 = *bolt12_mode.peek();
                    let bch_on = *bch_mode.peek();
                    let l1 = *onchain_btc_mode.peek();
                    let payto = selected_payto.peek().is_some();
                    #[cfg(feature = "scruple")]
                    let scr = *scruple_mode.peek();
                    #[cfg(not(feature = "scruple"))]
                    let scr = false;
                    !b12 && !bch_on && !l1 && !payto && !scr
                };
                if has_fetched
                    && has_no_initial_lightning
                    && initial_asset_is_none
                    && !user_picked
                    && on_default_empty_ln
                {
                    bolt12_mode.set(true);
                }
            });
        }));
    }

    // Fetch live Esplora sat/vB fee tiers when entering the On-Chain BTC tab.
    #[cfg(feature = "btc")]
    use_effect(move || {
        if !*onchain_btc_mode.read() {
            return;
        }
        let Some(port) = nostrblue_core::lifecycle::btc_onchain_port() else {
            return;
        };
        let ver = onchain_fee_guard.bump();
        spawn(async move {
            if let Ok(tiers) = port.fetch_fee_tiers().await
                && onchain_fee_guard.current() == ver
            {
                onchain_fee_tiers.set(tiers);
            }
        });
    });

    // Hydrate live BCH/fiat exchange rates when ZapModal mounts or switches into BCH mode.
    use_effect(move || {
        let _in_bch = *bch_mode.read();
        spawn(async move {
            crate::services::payments::btc_price::ensure_prices_fresh().await;
        });
    });
    {
        let initial_amount_prop = props.initial_amount;
        let min_amount_prop = props.min_amount;
        let max_amount_prop = props.max_amount;
        use_effect(use_reactive!(|initial_amount_prop, min_amount_prop, max_amount_prop| {
            let presets = crate::services::payments::quick_zap::current_zap_presets();
            let fallback = presets.first().copied().unwrap_or(21);
            let initial_amount = clamp_zap_amount(
                initial_amount_prop.unwrap_or(fallback),
                min_amount_prop,
                max_amount_prop,
            );
            let initial_custom_amount = if presets.contains(&initial_amount) {
                String::new()
            } else {
                initial_amount.to_string()
            };
            zap_amount.set(initial_amount);
            custom_amount.set(initial_custom_amount);
        }));
    }
    #[cfg(feature = "cashu")]
    {
        let recipient_pubkey = props.recipient_pubkey.clone();
        let lightning_only = props.lightning_only;
        use_effect(use_reactive!(|recipient_pubkey, lightning_only| {
            let current_version = nutzap_request_version.bump();
            if lightning_only {
                nutzap_mint.set(None);
                checking_nutzap.set(false);
                return;
            }
            let pubkey_snapshot = recipient_pubkey.clone();
            checking_nutzap.set(true);
            nutzap_mint.set(None);
            spawn(async move {
                let result = cashu::validate_nutzap_recipient(&pubkey_snapshot).await;
                if nutzap_request_version.current() != current_version {
                    log::debug!("Discarding stale nutzap eligibility result");
                    return;
                }
                match result {
                    Ok(mint) => nutzap_mint.set(Some(mint)),
                    Err(_) => nutzap_mint.set(None),
                }
                checking_nutzap.set(false);
            });
        }));
    }
    #[cfg(feature = "scruple")]
    {
        let recipient_pubkey = props.recipient_pubkey.clone();
        let lightning_only = props.lightning_only;
        use_effect(use_reactive!(|recipient_pubkey, lightning_only| {
            let ver = scruple_config_guard.bump();
            if lightning_only {
                scruple_tip_config.set(None);
                scruple_mode.set(false);
                return;
            }
            let pk = recipient_pubkey.clone();
            scruple_tip_config.set(scruple::peek_tip_config(&pk));
            scruple_rail_choice.set(None);
            spawn(async move {
                // On-demand `kind:0 + kind:10022` refresh (`P1-7`) so stale caches upgrade
                // automatically when opening ZapModal.
                let (cfg_res, _) = futures::future::join(
                    scruple::fetch_tip_config(&pk, true),
                    crate::stores::profiles::fetch_profile_from_relays(&pk),
                )
                .await;
                if scruple_config_guard.current() != ver {
                    return;
                }
                if let Ok(cfg) = cfg_res {
                    scruple_tip_config.set(cfg);
                }
            });
        }));
    }
    #[cfg(feature = "bch")]
    {
        let recipient_pubkey = props.recipient_pubkey.clone();
        let lightning_only = props.lightning_only;
        let initial_asset_is_none = props.initial_asset.is_none();
        use_effect(use_reactive!(|recipient_pubkey, lightning_only| {
            let ver = bch_addr_guard.bump();
            if lightning_only {
                bch_recipient_info.set(None);
                bch_mode.set(false);
                bch_loading_addr.set(false);
                return;
            }
            let pk = recipient_pubkey.clone();
            bch_recipient_info.set(bch::peek_recipient_info(&pk));
            bch_loading_addr.set(true);
            spawn(async move {
                let res = bch::fetch_recipient_bch_info(&pk, false).await;
                if bch_addr_guard.current() != ver {
                    return;
                }
                let has_bch_addr = res
                    .as_ref()
                    .and_then(|i| i.primary_address())
                    .is_some();
                bch_recipient_info.set(res);
                bch_loading_addr.set(false);
                let user_picked = *user_selected_tab.peek();
                let on_default_empty_ln = {
                    let b12 = *bolt12_mode.peek();
                    let bch_on = *bch_mode.peek();
                    let l1 = *onchain_btc_mode.peek();
                    let payto = selected_payto.peek().is_some();
                    #[cfg(feature = "scruple")]
                    let scr = *scruple_mode.peek();
                    #[cfg(not(feature = "scruple"))]
                    let scr = false;
                    !b12 && !bch_on && !l1 && !payto && !scr
                };
                if has_bch_addr
                    && has_no_initial_lightning
                    && initial_asset_is_none
                    && !user_picked
                    && on_default_empty_ln
                {
                    bch_mode.set(true);
                }
            });
        }));
    }
    #[cfg(feature = "bch")]
    {
        let recip_pk = props.recipient_pubkey.clone();
        let target_eid = props.event_id.clone();
        let target_coord = props.target_coordinate.clone();
        use_effect(move || {
            use crate::stores::bch::BchWalletStoreStoreExt;
            let ver = bch_fee_guard.bump();
            let in_bch_tab = *bch_mode.read();
            let sats = *bch_amount_sats.read();
            let wallet_store = bch::BCH_WALLET.resolve();
            let ready = *wallet_store.status().read() == bch::BchWalletStatus::Ready;
            let _utxo_tick = wallet_store.utxos().read().len();
            let _pending_tick = wallet_store.pending_spent_outpoints().read().len();
            let _frozen_tick = wallet_store.frozen_outpoints().read().len();
            let _spendable_tick = *wallet_store.spendable_sats().read();
            let _fee_rate_tick = *wallet_store.fee_rate_sat_per_byte().read();
            let use_op_ret = wallet_store.prefs().read().include_op_return_binding;
            let nipa3_bch = payto_targets
                .read()
                .iter()
                .find(|t| t.payto_type == "bitcoincash")
                .map(|t| t.address.clone());
            let kind0_bch = crate::stores::profiles::get_cached_profile(&recip_pk)
                .and_then(|p| p.bch_address);
            let addr_opt = bch_recipient_info
                .read()
                .as_ref()
                .and_then(|i| i.primary_address())
                .map(str::to_string)
                .or(nipa3_bch)
                .or(kind0_bch)
                .and_then(|raw| nostrblue_protocol::bch_tips::normalize_cashaddr(&raw).ok());
            if !in_bch_tab
                || !ready
                || sats < nostrblue_protocol::bch_tips::BCH_DUST_FLOOR_SATS
                || addr_opt.is_none()
            {
                bch_fee_estimate.set(None);
                bch_fee_insufficient.set(false);
                return;
            }
            let addr = addr_opt.unwrap();
            let op_bytes = if use_op_ret {
                nostrblue_protocol::bch_tips::compute_bch_tip_op_return(
                    &recip_pk,
                    target_eid.as_deref(),
                    target_coord.as_deref(),
                )
                .ok()
            } else {
                None
            };
            spawn(async move {
                let res = bch::estimate_send_fee(
                    &addr,
                    sats,
                    op_bytes.as_ref().map(|b| b.as_slice()),
                    None,
                )
                .await;
                if bch_fee_guard.current() != ver {
                    return;
                }
                match res {
                    Ok(est) => {
                        bch_fee_estimate.set(Some(est));
                        bch_fee_insufficient.set(false);
                    }
                    Err(err) => {
                        let is_insufficient = err.to_ascii_lowercase().contains("insufficient");
                        bch_fee_estimate.set(None);
                        bch_fee_insufficient.set(is_insufficient);
                    }
                }
            });
        });
    }
    let notify_success = move || {
        if let Some(cb) = props.on_success {
            cb.call(());
        }
        props.on_close.call(());
    };
    let effective_split_recipients: Vec<nostrblue_protocol::zap_splits::ZapSplitRecipient> =
        if !props.zap_split_recipients.is_empty() {
            props.zap_split_recipients.clone()
        } else {
            props
                .zap_splits
                .iter()
                .map(nostrblue_protocol::zap_splits::ZapSplitRecipient::from_zap_split)
                .collect()
        };
    let split_recipients_for_view = effective_split_recipients.clone();
    #[cfg(feature = "btc")]
    let split_recipients_for_onchain = effective_split_recipients.clone();
    let split_recipients_for_zap = effective_split_recipients;
    let recipient_pubkey_for_view = props.recipient_pubkey.clone();
    let recipient_pubkey_for_bolt12 = props.recipient_pubkey.clone();
    let event_id_for_bolt12 = props.event_id.clone();
    let target_coordinate_for_bolt12 = props.target_coordinate.clone();
    let target_kind_for_bolt12 = props.target_kind;
    let relay_hints_for_bolt12 = props.relay_hints.clone();
    #[cfg(feature = "btc")]
    let recipient_pubkey_for_onchain = props.recipient_pubkey.clone();
    #[cfg(feature = "btc")]
    let event_id_for_onchain = props.event_id.clone();
    #[cfg(feature = "btc")]
    let target_coordinate_for_onchain = props.target_coordinate.clone();
    #[cfg(feature = "btc")]
    let relay_hints_for_onchain = props.relay_hints.clone();
    #[cfg(feature = "scruple")]
    let recipient_pubkey_for_scruple = props.recipient_pubkey.clone();
    #[cfg(feature = "scruple")]
    let target_coordinate_for_scruple = props.target_coordinate.clone();
    #[cfg(feature = "scruple")]
    let target_kind_for_scruple = props.target_kind;
    #[cfg(feature = "scruple")]
    let event_id_for_scruple = props.event_id.clone();
    let recipient_pubkey_for_bch = props.recipient_pubkey.clone();
    #[cfg(feature = "bch")]
    let target_coordinate_for_bch = props.target_coordinate.clone();
    #[cfg(feature = "bch")]
    let target_kind_for_bch = props.target_kind;
    #[cfg(feature = "bch")]
    let event_id_for_bch = props.event_id.clone();
    let handle_zap = move |_| {
        if *lightning_ambiguous_locked.peek() {
            return;
        }
        let recipient_pubkey_str = props.recipient_pubkey.clone();
        let mut lud16 = props.lud16.clone();
        let mut lud06 = props.lud06.clone();
        let extra_tags = props.extra_tags.clone();
        let min_amount = props.min_amount;
        let max_amount = props.max_amount;
        #[cfg(feature = "cashu")]
        let lightning_only = props.lightning_only;
        // NIP-A3: when the profile declares a lightning payment target and
        // no kind-0 lightning address exists, zap the declared target (supports
        // both `lud16` addresses and bech32 `lnurl1...` targets).
        if lud16.is_none() && lud06.is_none()
            && let Some(target) = payto_targets
                .peek()
                .iter()
                .find(|t| crate::utils::nips::nipa3::render_kind_for(t)
                    == crate::utils::nips::nipa3::RenderKind::NativeLightning)
        {
            if let Some(parsed) =
                nostrblue_protocol::zap_splits::LightningSplitTarget::parse(&target.address)
            {
                let (l16, l06) = parsed.to_lud_pair();
                lud16 = l16;
                lud06 = l06;
            } else {
                lud16 = Some(target.address.clone());
            }
        }
        let amount = *zap_amount.peek();
        if let Err(err) = validate_zap_amount(amount, min_amount, max_amount) {
            error_msg.set(Some(err));
            return;
        }
        let message = zap_message.peek().clone();
        let visibility = *zap_visibility.peek();
        let event_id_str = props.event_id.clone();
        let target_coordinate_str = props.target_coordinate.clone();
        let target_kind_prop = props.target_kind;
        let relay_hints = props.relay_hints.clone();
        let split_recipients = split_recipients_for_zap.clone();
        let toast_api = toast;
        loading.set(true);
        error_msg.set(None);
        invoice.set(None);
        split_invoices.set(Vec::new());
        spawn(async move {
            let target_coordinate = target_coordinate_str
                .as_deref()
                .and_then(|c| nostr::nips::nip01::Coordinate::parse(c).ok());
            let effective_kind = target_kind_prop
                .or_else(|| target_coordinate.as_ref().map(|c| c.kind.as_u16()));
            let augment_zap_tags = |base: &[nostr::event::Tag], lnurl_val: Option<String>| {
                let mut tags = base.to_vec();
                if let Some(k) = effective_kind
                    && !tags.iter().any(|t| t.kind() == "k")
                {
                    tags.push(nostr::event::Tag::custom("k", [k.to_string()]));
                }
                if let Some(lnurl_str) = lnurl_val
                    && !tags.iter().any(|t| t.kind() == "lnurl")
                {
                    tags.push(nostr::event::Tag::custom("lnurl", [lnurl_str]));
                }
                tags
            };
            let signer_type = match visibility {
                ZapVisibility::Public | ZapVisibility::Private => match signer::get_signer() {
                    Some(s) => Some(s),
                    None => {
                        error_msg.set(Some(
                            "No signer available. Please connect a signer first.".to_string(),
                        ));
                        loading.set(false);
                        return;
                    }
                },
                ZapVisibility::Anonymous | ZapVisibility::NonZap => signer::get_signer(),
            };
            let event_id = if let Some(eid_str) = event_id_str {
                match EventId::parse(&eid_str) {
                    Ok(eid) => Some(eid),
                    Err(e) => {
                        error_msg.set(Some(format!("Invalid event ID: {}", e)));
                        loading.set(false);
                        return;
                    }
                }
            } else {
                None
            };
            let relays = if visibility == ZapVisibility::NonZap {
                Vec::new()
            } else {
                let collected = collect_zap_relays(relay_hints.as_ref()).await;
                if collected.is_empty() {
                    error_msg.set(Some("No relays available".to_string()));
                    loading.set(false);
                    return;
                }
                collected
            };
            // General NIP-57 / NIP-A3 zap split & forwarding flow
            // (largest-remainder exact sat allocation with NIP-A3 & LN-address fallbacks).
            if !split_recipients.is_empty() {
                let allocations =
                    nostrblue_protocol::zap_splits::compute_zap_split_recipient_allocations(
                        &split_recipients,
                        amount,
                    );
                let msg_opt = (!message.is_empty()).then(|| message.clone());
                let futs = allocations.into_iter().filter(|a| a.amount_sats > 0).map(|alloc| {
                    let relays_base = relays.clone();
                    let extra_tags = extra_tags.clone();
                    let signer_clone = signer_type.clone();
                    let msg_clone = msg_opt.clone();
                    let split_coord = target_coordinate.clone();
                    async move {
                        let (pk_opt, label, s_lud16, s_lud06) = if let Some(ref pk_hex) =
                            alloc.recipient.pubkey_hex
                        {
                            let pk = PublicKey::parse(pk_hex)
                                .map_err(|e| format!("Invalid split pubkey: {e}"))?;
                            let profile =
                                crate::stores::profiles::fetch_profile(pk_hex.clone())
                                    .await
                                    .ok();
                            let meta = profile
                                .as_ref()
                                .map(crate::stores::profiles::profile_to_metadata);
                            let label = profile
                                .as_ref()
                                .map(|p| p.get_display_name())
                                .unwrap_or_else(|| {
                                    crate::utils::format::truncate_pubkey(pk_hex)
                                });
                            let p_lud16 = meta.as_ref().and_then(|m| m.lud16.clone());
                            let p_lud06 = meta.as_ref().and_then(|m| m.lud06.clone());
                            // NIP-A3 fallback when split recipient lacks profile lud16/lud06.
                            let nipa3_ln = if p_lud16.is_none() && p_lud06.is_none() {
                                let targets = match crate::stores::payto_targets_cache::cached_targets(pk_hex) {
                                    Some(t) => t,
                                    None => {
                                        crate::stores::payto_targets_cache::fetch_targets(pk_hex.clone()).await;
                                        crate::stores::payto_targets_cache::peek_targets(pk_hex)
                                            .unwrap_or_default()
                                    }
                                };
                                targets
                                    .iter()
                                    .filter(|t| {
                                        crate::utils::nips::nipa3::render_kind_for(t)
                                            == crate::utils::nips::nipa3::RenderKind::NativeLightning
                                    })
                                    .find_map(|t| {
                                        nostrblue_protocol::zap_splits::LightningSplitTarget::parse(
                                            &t.address,
                                        )
                                    })
                            } else {
                                None
                            };
                            let resolved = alloc.recipient.resolve_lightning_target(
                                p_lud16.as_deref(),
                                p_lud06.as_deref(),
                                nipa3_ln.as_ref(),
                            );
                            let (l16, l06) = match resolved {
                                Some(lt) => lt.to_lud_pair(),
                                None if p_lud16.is_some() || p_lud06.is_some() => (p_lud16, p_lud06),
                                None => return Err(format!("{label}: no Lightning address")),
                            };
                            (Some(pk), label, l16, l06)
                        } else {
                            let Some(ref lt) = alloc.recipient.lightning_target else {
                                return Err("Split recipient missing Lightning address".to_string());
                            };
                            let label = lt.display_address().to_string();
                            let (l16, l06) = lt.to_lud_pair();
                            (None, label, l16, l06)
                        };

                        // Plain LNURL invoice (zero kind-9734 / zero `nostr=` param) for
                        // `ZapVisibility::NonZap` and LN-address-only split recipients.
                        if visibility == ZapVisibility::NonZap || pk_opt.is_none() {
                            let (pr, _) =
                                crate::services::payments::quick_zap::fetch_non_zap_invoice(
                                    s_lud16.as_deref(),
                                    s_lud06.as_deref(),
                                    alloc.amount_sats,
                                    msg_clone.as_deref(),
                                )
                                .await
                                .map_err(|e| format!("{label}: {e}"))?;
                            return Ok::<(String, u64, String), String>((
                                label,
                                alloc.amount_sats,
                                pr,
                            ));
                        }

                        let pk = pk_opt.ok_or_else(|| format!("{label}: missing pubkey"))?;
                        let mut target_relays = relays_base;
                        if let Some(ref hint) = alloc.recipient.relay_hint
                            && let Ok(r) = RelayUrl::parse(hint)
                            && !target_relays.contains(&r)
                        {
                            target_relays.insert(0, r);
                            target_relays.truncate(MAX_RELAYS);
                        }
                        let (pay_info, amount_msats) = lnurl::prepare_zap(
                            s_lud16.as_deref(),
                            s_lud06.as_deref(),
                            alloc.amount_sats,
                        )
                        .await
                        .map_err(|e| format!("{label}: {e}"))?;
                        let split_lnurl = lnurl::encode_lnurl_bech32(
                            s_lud16.as_deref(),
                            s_lud06.as_deref(),
                        );
                        let split_extra_tags = augment_zap_tags(&extra_tags, split_lnurl);
                        let zap_req = match visibility {
                            ZapVisibility::Public => {
                                let s = signer_clone
                                    .ok_or_else(|| format!("{label}: no signer available"))?;
                                let builder = lnurl::create_zap_request_unsigned(
                                    pk,
                                    target_relays,
                                    amount_msats,
                                    msg_clone,
                                    event_id,
                                    split_coord.clone(),
                                    &split_extra_tags,
                                );
                                sign_event_builder_with_signer(builder, s)
                                    .await
                                    .map_err(|e| format!("{label}: {e}"))?
                            }
                            ZapVisibility::Anonymous => dip03::build_anonymous_zap_request(
                                pk,
                                target_relays,
                                amount_msats,
                                msg_clone,
                                event_id,
                                split_coord.clone(),
                                &split_extra_tags,
                            )
                            .map_err(|e| format!("{label}: {e}"))?,
                            ZapVisibility::Private => dip03::build_private_zap_request(
                                pk,
                                target_relays,
                                amount_msats,
                                msg_clone,
                                event_id,
                                split_coord.clone(),
                                &split_extra_tags,
                            )
                            .await
                            .map_err(|e| format!("{label}: {e}"))?,
                            ZapVisibility::NonZap => {
                                return Err(format!("{label}: unexpected NonZap branch"));
                            }
                        };
                        let lnurl_param = if s_lud16.is_some() { None } else { s_lud06.as_deref() };
                        let inv_resp = lnurl::request_zap_invoice(
                            &pay_info.callback,
                            amount_msats,
                            &zap_req,
                            lnurl_param,
                        )
                        .await
                        .map_err(|e| format!("{label}: {e}"))?;
                        let req_json = zap_req.as_json();
                        check_zap_invoice(&inv_resp.pr, amount_msats, Some(&req_json))
                            .map_err(|e| format!("{label}: {e}"))?;
                        Ok::<(String, u64, String), String>((label, alloc.amount_sats, inv_resp.pr))
                    }
                });

                let results = futures::future::join_all(futs).await;
                let mut ready: Vec<(String, u64, String)> = Vec::new();
                let mut failures: Vec<String> = Vec::new();
                for res in results {
                    match res {
                        Ok(item) => ready.push(item),
                        Err(e) => failures.push(e),
                    }
                }
                if ready.is_empty() {
                    error_msg.set(Some(format!(
                        "Could not generate split invoices: {}",
                        failures.join("; ")
                    )));
                    loading.set(false);
                    return;
                }
                let chosen_override = selected_wallet_override.peek().clone();
                let mut legs: Vec<SplitInvoiceLeg> = ready
                    .into_iter()
                    .map(|(label, amount_sats, invoice)| SplitInvoiceLeg {
                        label,
                        amount_sats,
                        invoice,
                        status: SplitLegStatus::Pending,
                    })
                    .collect();

                let force_external_qr = chosen_override.as_deref()
                    == Some(nostrblue_protocol::wallet_keys::rail_ids::EXTERNAL_QR);
                let has_auto_instant = !crate::services::payments::rails::lightning_dispatch::ordered_ready_instant_rails(
                    1, true,
                )
                .is_empty();
                let should_attempt_instant =
                    !force_external_qr && (chosen_override.is_some() || has_auto_instant);

                // Do not auto-pay a partial subset when one or more split
                // recipients failed invoice generation — let the user inspect
                // the error and confirm paying the surviving invoices manually.
                if should_attempt_instant && failures.is_empty() {
                    let mut paid = 0usize;
                    let mut ambiguous_notes = Vec::new();
                    let mut failed_notes = Vec::new();
                    for leg in &mut legs {
                        if !split_leg_eligible_for_retry(&leg.status) {
                            continue;
                        }
                        let outcome = pay_split_leg_with_preference(
                            &leg.invoice,
                            leg.amount_sats,
                            chosen_override.as_deref(),
                        )
                        .await;
                        match &outcome {
                            SplitLegStatus::Paid { .. } => paid += 1,
                            SplitLegStatus::Ambiguous { reason, .. } => {
                                ambiguous_notes.push(format!("{}: {reason}", leg.label));
                            }
                            SplitLegStatus::Failed { reason } => {
                                failed_notes.push(format!("{}: {reason}", leg.label));
                            }
                            SplitLegStatus::Pending => {}
                        }
                        leg.status = outcome;
                    }
                    let all_paid = legs
                        .iter()
                        .all(|leg| matches!(leg.status, SplitLegStatus::Paid { .. }));
                    if all_paid {
                        loading.set(false);
                        zap_sent(&toast_api, &format!("split zap ({paid} recipients)"));
                        notify_success();
                        return;
                    }
                    if paid > 0 {
                        toast_api.info(
                            format!("Paid {paid} of {} split recipients", legs.len()),
                            ToastOptions::new()
                                .description("Review remaining recipient statuses below.")
                                .duration(Duration::from_secs(3)),
                        );
                    }
                    let mut summary_errs = Vec::new();
                    summary_errs.extend(ambiguous_notes);
                    summary_errs.extend(failed_notes);
                    if !summary_errs.is_empty() {
                        error_msg.set(Some(summary_errs.join("; ")));
                    }
                    split_invoices.set(legs);
                    loading.set(false);
                    return;
                }
                if !failures.is_empty() {
                    error_msg.set(Some(failures.join("; ")));
                }
                split_invoices.set(legs);
                loading.set(false);
                return;
            }
            let recipient_pubkey = match PublicKey::parse(&recipient_pubkey_str) {
                Ok(pk) => pk,
                Err(e) => {
                    error_msg.set(Some(format!("Invalid recipient pubkey: {}", e)));
                    loading.set(false);
                    return;
                }
            };
            let chosen_override = selected_wallet_override.read().clone();
            let settings_snap = settings_store::SETTINGS.read().clone();
            let ordered_btc_rails = settings_snap.payments.effective_ordered_rails_for_asset(
                nostrblue_protocol::wallet_keys::PaymentAssetKind::BtcSats,
                &settings_snap,
            );
            let candidate_rails: Vec<String> = if let Some(ref forced_rail) = chosen_override {
                vec![forced_rail.clone()]
            } else {
                ordered_btc_rails
            };
            let is_forced = chosen_override.is_some();

            // Dispatch NIP-61 Cashu Nutzap BEFORE `lnurl::prepare_zap` whenever
            // `CASHU_DIRECT` is forced/first-priority OR the recipient has no
            // Lightning address (`lud16`/`lud06`), so Nutzap-only recipients work.
            #[cfg(feature = "cashu")]
            let mut attempted_early_nutzap = false;
            #[cfg(feature = "cashu")]
            {
                use nostrblue_protocol::wallet_keys::rail_ids;
                let has_ln_addr = lud16.is_some() || lud06.is_some();
                let should_try_early_nutzap = !lightning_only
                    && visibility == ZapVisibility::Public
                    && (candidate_rails.first().map(|r| r.as_str())
                        == Some(rail_ids::CASHU_DIRECT)
                        || (!has_ln_addr
                            && candidate_rails.iter().any(|r| r == rail_ids::CASHU_DIRECT)));
                if should_try_early_nutzap {
                    attempted_early_nutzap = true;
                    use futures::future::{select, Either};
                    let timeout = async {
                        crate::platform::timer::sleep_ms(5000).await;
                    };
                    let check_done = async {
                        while *checking_nutzap.peek() {
                            crate::platform::timer::sleep_ms(100).await;
                        }
                    };
                    if matches!(
                        select(Box::pin(timeout), Box::pin(check_done)).await,
                        Either::Left(_)
                    ) {
                        log::warn!(
                            "Nutzap eligibility check timed out before LNURL fallback"
                        );
                    }
                    let selected_nutzap_mint = nutzap_mint.read().clone();
                    if let Some(mint) = selected_nutzap_mint.as_ref()
                        && mint.unit == "sat"
                    {
                        let normalized_mint_url = cashu::normalize_mint_url(&mint.url);
                        let balance = cashu::get_mint_unit_spendable_balance(
                            &normalized_mint_url,
                            &mint.unit,
                        );
                        if balance >= amount {
                            let nutzap_event_id = event_id.as_ref().map(|e| e.to_hex());
                            let nutzap_comment_opt = if message.is_empty() {
                                None
                            } else {
                                Some(message.clone())
                            };
                            match cashu::send_nutzap(
                                &recipient_pubkey_str,
                                amount,
                                nutzap_event_id.as_deref(),
                                None,
                                nutzap_comment_opt.as_deref(),
                            )
                            .await
                            {
                                Ok(result) => {
                                    loading.set(false);
                                    toast_api.success(
                                        "Nutzap sent!".to_string(),
                                        ToastOptions::new()
                                            .description(format!(
                                                "Sent {} sats via ecash (fee: {} sats)",
                                                result.amount, result.fee,
                                            ))
                                            .duration(Duration::from_secs(3))
                                            .permanent(false),
                                    );
                                    notify_success();
                                    return;
                                }
                                Err(e) => {
                                    log::warn!("Early Nutzap attempt failed: {e}");
                                    if !has_ln_addr || is_forced {
                                        error_msg.set(Some(format!("Nutzap failed: {e}")));
                                        loading.set(false);
                                        return;
                                    }
                                }
                            }
                        } else if !has_ln_addr {
                            error_msg.set(Some(format!(
                                "Insufficient Cashu balance on shared Nutzap mint ({balance} sats available, {amount} sats needed)."
                            )));
                            loading.set(false);
                            return;
                        }
                    } else if !has_ln_addr {
                        error_msg.set(Some(
                            "Recipient has no Lightning address and no shared satoshi Nutzap mint was found."
                                .to_string(),
                        ));
                        loading.set(false);
                        return;
                    }
                }
            }

            let msg_opt = if message.is_empty() {
                None
            } else {
                Some(message.clone())
            };
            let (inv, amount_msats, zap_request_json) = if visibility == ZapVisibility::NonZap {
                match crate::services::payments::quick_zap::fetch_non_zap_invoice(
                    lud16.as_deref(),
                    lud06.as_deref(),
                    amount,
                    msg_opt.as_deref(),
                )
                .await
                {
                    Ok((pr, msats)) => (pr, msats, None::<String>),
                    Err(e) => {
                        error_msg.set(Some(e));
                        loading.set(false);
                        return;
                    }
                }
            } else {
                let (pay_info, amount_msats) =
                    match lnurl::prepare_zap(lud16.as_deref(), lud06.as_deref(), amount).await {
                        Ok(info) => info,
                        Err(e) => {
                            error_msg.set(Some(format!("Failed to prepare zap: {}", e)));
                            loading.set(false);
                            return;
                        }
                    };
                let single_lnurl = lnurl::encode_lnurl_bech32(lud16.as_deref(), lud06.as_deref());
                let single_extra_tags = augment_zap_tags(&extra_tags, single_lnurl);
                let zap_request = match visibility {
                    ZapVisibility::Public => {
                        let Some(s) = signer_type.clone() else {
                            error_msg.set(Some(
                                "No signer available. Please connect a signer first.".to_string(),
                            ));
                            loading.set(false);
                            return;
                        };
                        let builder = lnurl::create_zap_request_unsigned(
                            recipient_pubkey,
                            relays,
                            amount_msats,
                            msg_opt,
                            event_id,
                            target_coordinate.clone(),
                            &single_extra_tags,
                        );
                        match sign_event_builder_with_signer(builder, s).await {
                            Ok(event) => event,
                            Err(e) => {
                                error_msg.set(Some(format!("Failed to sign zap request: {}", e)));
                                loading.set(false);
                                return;
                            }
                        }
                    }
                    ZapVisibility::Anonymous => {
                        match dip03::build_anonymous_zap_request(
                            recipient_pubkey,
                            relays,
                            amount_msats,
                            msg_opt,
                            event_id,
                            target_coordinate.clone(),
                            &single_extra_tags,
                        ) {
                            Ok(event) => event,
                            Err(e) => {
                                error_msg.set(Some(format!("Failed to create anonymous zap: {}", e)));
                                loading.set(false);
                                return;
                            }
                        }
                    }
                    ZapVisibility::Private => {
                        match dip03::build_private_zap_request(
                            recipient_pubkey,
                            relays,
                            amount_msats,
                            msg_opt,
                            event_id,
                            target_coordinate.clone(),
                            &single_extra_tags,
                        )
                        .await
                        {
                            Ok(event) => event,
                            Err(e) => {
                                error_msg.set(Some(format!("Failed to create private zap: {}", e)));
                                loading.set(false);
                                return;
                            }
                        }
                    }
                    ZapVisibility::NonZap => {
                        error_msg.set(Some("Unexpected NonZap branch".to_string()));
                        loading.set(false);
                        return;
                    }
                };
                let lnurl_param = if lud16.is_some() {
                    None
                } else {
                    lud06.as_deref()
                };
                let inv = match lnurl::request_zap_invoice(
                    &pay_info.callback,
                    amount_msats,
                    &zap_request,
                    lnurl_param,
                )
                .await
                {
                    Ok(response) => response.pr,
                    Err(e) => {
                        error_msg.set(Some(format!("Failed to get invoice: {}", e)));
                        loading.set(false);
                        return;
                    }
                };
                (inv, amount_msats, Some(zap_request.as_json()))
            };
            let inv_clone = inv.clone();
            // Never show or pay an invoice that is not exactly what was
            // approved. This guards the WebLN and QR paths below as well.
            if let Err(e) =
                check_zap_invoice(&inv_clone, amount_msats, zap_request_json.as_deref())
            {
                error_msg.set(Some(format!("Refusing to pay: {}", e)));
                loading.set(false);
                return;
            }
            let nwc_available = nwc_store::is_connected();

            {
                #[cfg(any(
                    feature = "cashu",
                    feature = "scruple",
                    feature = "bch",
                    feature = "spark"
                ))]
                use crate::services::payments::coordinator::{
                    self, CoordinatorPayOutcome, PaymentTarget,
                };
                use nostrblue_protocol::wallet_keys::rail_ids;

                for rail_id in candidate_rails {
                    match rail_id.as_str() {
                        rail_ids::EXTERNAL_QR => {
                            invoice.set(Some(inv_clone.clone()));
                            loading.set(false);
                            return;
                        }
                        #[cfg(feature = "cashu")]
                        rail_ids::CASHU_DIRECT
                            if !attempted_early_nutzap
                                && !lightning_only
                                && visibility == ZapVisibility::Public =>
                        {
                            use futures::future::{select, Either};
                            let timeout = async {
                                crate::platform::timer::sleep_ms(5000).await;
                            };
                            let check_done = async {
                                while *checking_nutzap.peek() {
                                    crate::platform::timer::sleep_ms(100).await;
                                }
                            };
                            if matches!(
                                select(Box::pin(timeout), Box::pin(check_done)).await,
                                Either::Left(_)
                            ) {
                                log::warn!(
                                    "Nutzap eligibility check timed out, trying next Lightning rail"
                                );
                            }
                            let selected_nutzap_mint = nutzap_mint.read().clone();
                            if let Some(mint) = selected_nutzap_mint.as_ref()
                                && mint.unit == "sat"
                            {
                                let normalized_mint_url = cashu::normalize_mint_url(&mint.url);
                                let balance = cashu::get_mint_unit_spendable_balance(
                                    &normalized_mint_url,
                                    &mint.unit,
                                );
                                if balance >= amount {
                                    let nutzap_event_id = event_id.as_ref().map(|e| e.to_hex());
                                    let nutzap_comment_opt = if message.is_empty() {
                                        None
                                    } else {
                                        Some(message.clone())
                                    };
                                    match cashu::send_nutzap(
                                        &recipient_pubkey_str,
                                        amount,
                                        nutzap_event_id.as_deref(),
                                        None,
                                        nutzap_comment_opt.as_deref(),
                                    )
                                    .await
                                    {
                                        Ok(result) => {
                                            loading.set(false);
                                            toast_api.success(
                                                "Nutzap sent!".to_string(),
                                                ToastOptions::new()
                                                    .description(format!(
                                                        "Sent {} sats via ecash (fee: {} sats)",
                                                        result.amount, result.fee,
                                                    ))
                                                    .duration(Duration::from_secs(3))
                                                    .permanent(false),
                                            );
                                            notify_success();
                                            return;
                                        }
                                        Err(e) => {
                                            log::warn!("Nutzap failed, trying next rail: {e}");
                                            if is_forced {
                                                error_msg.set(Some(format!("Nutzap failed: {e}")));
                                                invoice.set(Some(inv));
                                                loading.set(false);
                                                return;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        #[cfg(feature = "spark")]
                        rail_ids::SPARK => {
                            use crate::stores::spark::{
                                self, SparkWalletStoreStoreExt, SPARK_WALLET,
                            };
                            let bal = *SPARK_WALLET.resolve().balance_sats().peek();
                            let spark_can_try = spark::has_effective_api_key()
                                && spark::has_active_spark_key()
                                && spark::check_terms_accepted()
                                && (!spark::is_wallet_ready() || bal >= amount);
                            if !spark_can_try && !is_forced {
                                continue;
                            }
                            if let Err(e) =
                                check_zap_invoice(&inv_clone, amount_msats, zap_request_json.as_deref())
                            {
                                error_msg.set(Some(format!("Refusing to pay: {e}")));
                                loading.set(false);
                                return;
                            }
                            let target = PaymentTarget {
                                amount_sats: amount,
                                bolt11: Some(inv_clone.clone()),
                                ..Default::default()
                            };
                            match coordinator::pay_via_rail(rail_ids::SPARK, &target, None).await {
                                CoordinatorPayOutcome::Paid { .. } => {
                                    loading.set(false);
                                    zap_sent(&toast_api, "Spark Lightning");
                                    notify_success();
                                    return;
                                }
                                CoordinatorPayOutcome::Ambiguous { reason, .. } => {
                                    // NEVER fall through or allow one-click retry on ambiguous Lightning settlement!
                                    lightning_ambiguous_locked.set(true);
                                    error_msg.set(Some(format!(
                                        "Payment status uncertain — do NOT retry before checking your wallet: {reason}"
                                    )));
                                    loading.set(false);
                                    return;
                                }
                                CoordinatorPayOutcome::Failed { reason, .. } => {
                                    log::warn!("Spark zap failed (safe to fall back): {reason}");
                                    if is_forced {
                                        error_msg.set(Some(reason));
                                        invoice.set(Some(inv));
                                        loading.set(false);
                                        return;
                                    }
                                }
                            }
                        }
                        #[cfg(feature = "cashu")]
                        rail_ids::CASHU_LIGHTNING => {
                            let cashu_can_try =
                                coordinator::pick_cashu_mint(amount, &[])
                                    .is_some_and(|(_, bal)| bal >= amount);
                            if !cashu_can_try && !is_forced {
                                continue;
                            }
                            if let Err(e) =
                                check_zap_invoice(&inv_clone, amount_msats, zap_request_json.as_deref())
                            {
                                error_msg.set(Some(format!("Refusing to pay: {e}")));
                                loading.set(false);
                                return;
                            }
                            let target = PaymentTarget {
                                amount_sats: amount,
                                bolt11: Some(inv_clone.clone()),
                                ..Default::default()
                            };
                            match coordinator::pay_via_rail(
                                rail_ids::CASHU_LIGHTNING,
                                &target,
                                None,
                            )
                            .await
                            {
                                CoordinatorPayOutcome::Paid { .. } => {
                                    loading.set(false);
                                    zap_sent(&toast_api, "Cashu Lightning");
                                    notify_success();
                                    return;
                                }
                                CoordinatorPayOutcome::Ambiguous { reason, .. } => {
                                    lightning_ambiguous_locked.set(true);
                                    error_msg.set(Some(format!(
                                        "Payment status uncertain — do NOT retry before checking your Cashu wallet: {reason}"
                                    )));
                                    loading.set(false);
                                    return;
                                }
                                CoordinatorPayOutcome::Failed { reason, .. } => {
                                    log::warn!("Cashu Lightning zap failed: {reason}");
                                    if is_forced {
                                        error_msg.set(Some(reason));
                                        invoice.set(Some(inv));
                                        loading.set(false);
                                        return;
                                    }
                                }
                            }
                        }
                        rail_ids::NWC if nwc_available => {
                            match zap_with_nwc(
                                &inv_clone,
                                amount_msats,
                                zap_request_json.as_deref(),
                                toast_api,
                                loading,
                            )
                            .await
                            {
                                NwcZapResult::Paid => {
                                    notify_success();
                                    return;
                                }
                                NwcZapResult::Failed => {
                                    if is_forced {
                                        error_msg.set(Some(
                                            "NWC payment failed. You can retry or pay the invoice below."
                                                .to_string(),
                                        ));
                                        invoice.set(Some(inv));
                                        loading.set(false);
                                        return;
                                    }
                                }
                                NwcZapResult::Ambiguous(msg) => {
                                    lightning_ambiguous_locked.set(true);
                                    error_msg.set(Some(format!(
                                        "Payment status uncertain — do NOT retry before checking your NWC wallet: {msg}"
                                    )));
                                    loading.set(false);
                                    return;
                                }
                                NwcZapResult::Refused(e) => {
                                    error_msg.set(Some(format!("Refusing to pay: {e}")));
                                    loading.set(false);
                                    return;
                                }
                            }
                        }
                        #[cfg(any(
                            feature = "cashu",
                            feature = "scruple",
                            feature = "bch",
                            feature = "spark"
                        ))]
                        rail_ids::CLINK_DEBIT => {
                            let clink_ready = crate::stores::clink_store::has_active_debit();
                            if !clink_ready && !is_forced {
                                continue;
                            }
                            if let Err(e) =
                                check_zap_invoice(&inv_clone, amount_msats, zap_request_json.as_deref())
                            {
                                error_msg.set(Some(format!("Refusing to pay: {e}")));
                                loading.set(false);
                                return;
                            }
                            let target = PaymentTarget {
                                amount_sats: amount,
                                bolt11: Some(inv_clone.clone()),
                                ..Default::default()
                            };
                            match coordinator::pay_via_rail(rail_ids::CLINK_DEBIT, &target, None)
                                .await
                            {
                                CoordinatorPayOutcome::Paid { .. } => {
                                    loading.set(false);
                                    zap_sent(&toast_api, "CLINK Debit");
                                    notify_success();
                                    return;
                                }
                                CoordinatorPayOutcome::Ambiguous { reason, .. } => {
                                    lightning_ambiguous_locked.set(true);
                                    error_msg.set(Some(format!(
                                        "Payment status uncertain — do NOT retry before checking your CLINK wallet: {reason}"
                                    )));
                                    loading.set(false);
                                    return;
                                }
                                CoordinatorPayOutcome::Failed { reason, .. } => {
                                    log::warn!("CLINK Debit zap failed: {reason}");
                                    if is_forced {
                                        error_msg.set(Some(reason));
                                        invoice.set(Some(inv));
                                        loading.set(false);
                                        return;
                                    }
                                }
                            }
                        }
                        rail_ids::WEBLN if webln_available => {
                            if let Err(e) =
                                check_zap_invoice(&inv_clone, amount_msats, zap_request_json.as_deref())
                            {
                                error_msg.set(Some(format!("Refusing to pay: {e}")));
                                loading.set(false);
                                return;
                            }
                            match lightning::pay_webln(&inv_clone).await {
                                Ok(()) => {
                                    loading.set(false);
                                    zap_sent(&toast_api, "WebLN");
                                    notify_success();
                                    return;
                                }
                                Err(e) => {
                                    log::info!("WebLN payment failed: {e}");
                                    if is_forced {
                                        error_msg.set(Some(format!("WebLN payment failed: {e}")));
                                        invoice.set(Some(inv));
                                        loading.set(false);
                                        return;
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            invoice.set(Some(inv));
            loading.set(false);
        });
    };
    rsx! {
        Modal {
            open: open,
            size: ModalSize::Md,
            class: "bg-background shadow-lg mx-4 max-h-[90vh] overflow-y-auto scrollbar-styled".to_string(),
            on_close: Some(props.on_close),
            div { class: "flex items-center justify-between p-4 border-b border-border",
                div { class: "min-w-0",
                    DialogTitle { class: "text-xl font-bold", "⚡ Zap {props.recipient_name}" }
                    if let Some(sub) = props.subtitle.as_ref() {
                        p { class: "text-sm text-muted-foreground mt-0.5 truncate", "{sub}" }
                    }
                }
                DialogDescription {
                    class: "sr-only",
                    "Send sats to {props.recipient_name}, publicly, anonymously, privately, or as a plain Lightning payment"
                }
                button {
                    r#type: "button",
                    aria_label: "Close",
                    class: "text-muted-foreground hover:text-foreground",
                    onclick: move |_| props.on_close.call(()),
                    "✕"
                }
            }
            div { class: "p-4 space-y-4",
                if let Some(target_sats) = props.zapraiser_target_sats {
                    {
                        let pct = ((props.zapraiser_raised_sats as f64 / target_sats.max(1) as f64) * 100.0).min(100.0);
                        rsx! {
                            div { class: "rounded-lg border border-amber-500/30 bg-amber-500/10 p-3 space-y-1.5",
                                div { class: "flex items-center justify-between text-xs font-medium",
                                    span { class: "text-amber-700 dark:text-amber-300", "⚡ ZapRaiser Goal" }
                                    span { class: "font-mono", "{props.zapraiser_raised_sats} / {target_sats} sats ({pct:.0}%)" }
                                }
                                div { class: "w-full h-2 rounded-full bg-muted overflow-hidden",
                                    div {
                                        class: "h-full bg-amber-500 transition-all",
                                        style: "width: {pct:.1}%;",
                                    }
                                }
                            }
                        }
                    }
                }
                if let Some(err) = error_msg.read().as_ref() {
                    div { class: "bg-destructive/10 border border-destructive/25 text-destructive p-3 rounded text-xs break-words",
                        "{err}"
                    }
                }
                if !split_invoices.read().is_empty() {
                    {
                        let legs_snapshot = split_invoices.read().clone();
                        let has_retryable = legs_snapshot
                            .iter()
                            .any(|l| split_leg_eligible_for_retry(&l.status));
                        let has_ambiguous = legs_snapshot
                            .iter()
                            .any(|l| matches!(l.status, SplitLegStatus::Ambiguous { .. }));
                        let force_external_qr = selected_wallet_override.read().as_deref()
                            == Some(nostrblue_protocol::wallet_keys::rail_ids::EXTERNAL_QR);
                        let toast_retry = toast;
                        rsx! {
                            div { class: "space-y-3",
                                div { class: "flex items-center justify-between gap-2",
                                    p { class: "text-sm font-medium", "Split Zap Invoices" }
                                    if has_retryable && !force_external_qr {
                                        button {
                                            r#type: "button",
                                            disabled: *retrying_splits.read(),
                                            class: "px-3 py-1 rounded text-xs font-medium bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 transition cursor-pointer",
                                            onclick: move |_| {
                                                if *retrying_splits.peek() {
                                                    return;
                                                }
                                                retrying_splits.set(true);
                                                error_msg.set(None);
                                                let chosen_override = selected_wallet_override.peek().clone();
                                                let mut updated = split_invoices.peek().clone();
                                                spawn(async move {
                                                    let mut errs = Vec::new();
                                                    let mut newly_paid = 0usize;
                                                    for leg in &mut updated {
                                                        // CRITICAL: NEVER retry `Paid` or `Ambiguous` legs!
                                                        if !split_leg_eligible_for_retry(&leg.status) {
                                                            continue;
                                                        }
                                                        let outcome = pay_split_leg_with_preference(
                                                            &leg.invoice,
                                                            leg.amount_sats,
                                                            chosen_override.as_deref(),
                                                        )
                                                        .await;
                                                        match &outcome {
                                                            SplitLegStatus::Paid { .. } => newly_paid += 1,
                                                            SplitLegStatus::Ambiguous { reason, .. }
                                                            | SplitLegStatus::Failed { reason } => {
                                                                errs.push(format!("{}: {reason}", leg.label));
                                                            }
                                                            SplitLegStatus::Pending => {}
                                                        }
                                                        leg.status = outcome;
                                                    }
                                                    let all_paid = updated
                                                        .iter()
                                                        .all(|l| matches!(l.status, SplitLegStatus::Paid { .. }));
                                                    split_invoices.set(updated.clone());
                                                    retrying_splits.set(false);
                                                    if all_paid {
                                                        zap_sent(
                                                            &toast_retry,
                                                            &format!("split zap ({} recipients)", updated.len()),
                                                        );
                                                        notify_success();
                                                    } else {
                                                        if newly_paid > 0 {
                                                            toast_retry.info(
                                                                format!("Paid {newly_paid} additional split recipient(s)"),
                                                                ToastOptions::new().duration(Duration::from_secs(3)),
                                                            );
                                                        }
                                                        if !errs.is_empty() {
                                                            error_msg.set(Some(errs.join("; ")));
                                                        }
                                                    }
                                                });
                                            },
                                            if *retrying_splits.read() {
                                                "Retrying…"
                                            } else {
                                                "Retry Unpaid Legs"
                                            }
                                        }
                                    }
                                }
                                if has_ambiguous {
                                    div { class: "rounded-lg border border-amber-500/30 bg-amber-500/10 p-2.5 text-xs text-amber-800 dark:text-amber-200",
                                        "One or more split payments have an uncertain status and are skipped during retry to prevent double-paying. Check your wallet history before manually paying any ambiguous leg."
                                    }
                                }
                                for (idx, leg) in legs_snapshot.into_iter().enumerate() {
                                    div {
                                        key: "split-inv-{idx}",
                                        class: "rounded-lg border border-border p-3 space-y-2",
                                        div { class: "flex items-center justify-between gap-2 text-xs font-medium",
                                            span { class: "truncate", "{leg.label}" }
                                            span { class: "text-amber-600 dark:text-amber-400 font-mono shrink-0", "⚡ {leg.amount_sats} sats" }
                                        }
                                        match leg.status {
                                            SplitLegStatus::Paid { via } => rsx! {
                                                div { class: "text-xs font-medium text-emerald-600 dark:text-emerald-400",
                                                    "✓ Paid via {via}"
                                                }
                                            },
                                            SplitLegStatus::Ambiguous { reason, confirmed_manual_override } => rsx! {
                                                div { class: "space-y-2",
                                                    div { class: "rounded border border-amber-500/30 bg-amber-500/10 px-2.5 py-1.5 text-xs text-amber-800 dark:text-amber-200",
                                                        "⚠ Uncertain status (not retried): {reason}"
                                                    }
                                                    if confirmed_manual_override {
                                                        div { class: "flex items-center gap-2",
                                                            input {
                                                                r#type: "text",
                                                                readonly: true,
                                                                value: "{leg.invoice}",
                                                                class: "flex-1 px-2 py-1 text-xs font-mono bg-muted rounded border border-border",
                                                            }
                                                            crate::components::CopyButton { value: leg.invoice.clone() }
                                                        }
                                                    } else {
                                                        button {
                                                            r#type: "button",
                                                            class: "text-xs text-amber-700 dark:text-amber-300 underline hover:opacity-80 cursor-pointer",
                                                            onclick: move |_| {
                                                                let mut current_legs = split_invoices.write();
                                                                if let Some(SplitInvoiceLeg {
                                                                    status:
                                                                        SplitLegStatus::Ambiguous {
                                                                            confirmed_manual_override,
                                                                            ..
                                                                        },
                                                                    ..
                                                                }) = current_legs.get_mut(idx)
                                                                {
                                                                    *confirmed_manual_override = true;
                                                                }
                                                            },
                                                            "I checked my wallet — reveal invoice for manual payment"
                                                        }
                                                    }
                                                }
                                            },
                                            SplitLegStatus::Failed { reason } => rsx! {
                                                div { class: "space-y-2",
                                                    p { class: "text-xs text-destructive break-words",
                                                        "Failed: {reason}"
                                                    }
                                                    div { class: "flex items-center gap-2",
                                                        input {
                                                            r#type: "text",
                                                            readonly: true,
                                                            value: "{leg.invoice}",
                                                            class: "flex-1 px-2 py-1 text-xs font-mono bg-muted rounded border border-border",
                                                        }
                                                        crate::components::CopyButton { value: leg.invoice.clone() }
                                                    }
                                                }
                                            },
                                            SplitLegStatus::Pending => rsx! {
                                                div { class: "flex items-center gap-2",
                                                    input {
                                                        r#type: "text",
                                                        readonly: true,
                                                        value: "{leg.invoice}",
                                                        class: "flex-1 px-2 py-1 text-xs font-mono bg-muted rounded border border-border",
                                                    }
                                                    crate::components::CopyButton { value: leg.invoice.clone() }
                                                }
                                            },
                                        }
                                    }
                                }
                                div { class: "flex justify-end pt-1",
                                    button {
                                        r#type: "button",
                                        class: "px-4 py-1.5 rounded text-xs font-medium bg-secondary text-secondary-foreground hover:bg-secondary/90 transition cursor-pointer",
                                        onclick: move |_| props.on_close.call(()),
                                        "Close"
                                    }
                                }
                            }
                        }
                    }
                } else if let Some(inv) = invoice.read().clone() {
                    LightningInvoicePanel {
                        invoice: inv,
                        on_paid: move |_| notify_success(),
                    }
                } else {
                    if should_show_zap_split_recipients_banner(&split_recipients_for_view, &recipient_pubkey_for_view) {
                        {
                            let allocs = nostrblue_protocol::zap_splits::compute_zap_split_recipient_allocations(
                                &split_recipients_for_view,
                                *zap_amount.read(),
                            );
                            let is_single_forward = allocs.len() == 1;
                            rsx! {
                                div {
                                    class: if is_single_forward {
                                        "rounded-lg border border-amber-500/30 bg-amber-500/10 p-3 space-y-1.5"
                                    } else {
                                        "rounded-lg border border-border bg-muted/40 p-3 space-y-1.5"
                                    },
                                    div { class: "text-xs font-semibold text-foreground",
                                        if is_single_forward {
                                            "Zap Forwarding (100% forwarded to another recipient)"
                                        } else {
                                            "Zap Split ({allocs.len()} recipients)"
                                        }
                                    }
                                    for alloc in allocs {
                                        {
                                            let key = alloc.recipient.dedup_key();
                                            let name = if let Some(ref pk) = alloc.recipient.pubkey_hex {
                                                crate::stores::profiles::get_profile_tracked(pk)
                                                    .and_then(|m| m.display_name.or(m.name))
                                                    .filter(|s| !s.trim().is_empty())
                                                    .unwrap_or_else(|| crate::utils::format::truncate_pubkey(pk))
                                            } else {
                                                alloc
                                                    .recipient
                                                    .lightning_target
                                                    .as_ref()
                                                    .map(|lt| lt.display_address().to_string())
                                                    .unwrap_or_else(|| "Lightning recipient".to_string())
                                            };
                                            rsx! {
                                                div {
                                                    key: "split-{key}",
                                                    class: "flex items-center justify-between text-xs text-muted-foreground",
                                                    span { class: "truncate", "{name} ({alloc.percentage:.0}%)" }
                                                    span { class: "font-mono text-foreground shrink-0", "{alloc.amount_sats} sats" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if props.lightning_only {
                        div { class: "bg-amber-500/10 border border-amber-500/20 rounded-lg px-3 py-2 text-xs text-amber-700 dark:text-amber-300",
                            "Zap poll votes use Lightning NIP-57 receipts."
                        }
                    } else {
                        {
                            // NIP-A3: method chips offer alternative payment
                            // targets alongside the Lightning zap flow.
                            let generic_targets: Vec<crate::utils::nips::nipa3::PayToTarget> =
                                payto_targets
                                    .read()
                                    .iter()
                                    .filter(|t| crate::utils::nips::nipa3::render_kind_for(t)
                                        != crate::utils::nips::nipa3::RenderKind::NativeLightning)
                                    .cloned()
                                    .collect();
                            #[cfg(feature = "scruple")]
                            let kind0_scruple_l1_for_chip =
                                crate::stores::profiles::get_cached_profile(
                                    &recipient_pubkey_for_scruple,
                                )
                                .and_then(|p| p.raw_metadata_json)
                                .and_then(|raw| {
                                    nostrblue_protocol::scruple_tips::parse_kind0_scruple_fields(
                                        &raw,
                                    )
                                    .l1_address
                                });
                            #[cfg(feature = "scruple")]
                            let show_scruple_chip = scruple_tip_config.read().is_some()
                                || generic_targets.iter().any(|t| t.payto_type == "scruple")
                                || kind0_scruple_l1_for_chip.is_some();
                            #[cfg(not(feature = "scruple"))]
                            let show_scruple_chip = false;
                            let profile_bch_addr = crate::stores::profiles::get_cached_profile(
                                &recipient_pubkey_for_bch,
                            )
                            .and_then(|p| p.bch_address);
                            let nipa3_bch_addr = generic_targets
                                .iter()
                                .find(|t| t.payto_type == "bitcoincash")
                                .map(|t| t.address.clone());
                            #[cfg(feature = "bch")]
                            let discovered_bch_addr = bch_recipient_info
                                .read()
                                .as_ref()
                                .and_then(|i| i.primary_address())
                                .map(str::to_string)
                                .or_else(|| nipa3_bch_addr.clone())
                                .or_else(|| profile_bch_addr.clone());
                            #[cfg(not(feature = "bch"))]
                            let discovered_bch_addr =
                                nipa3_bch_addr.clone().or_else(|| profile_bch_addr.clone());
                            let user_bch_enabled = {
                                let settings = settings_store::SETTINGS.read();
                                settings.payments.is_asset_enabled(
                                    nostrblue_protocol::wallet_keys::PaymentAssetKind::BchSats,
                                    &settings,
                                )
                            };
                            let show_bch_chip = discovered_bch_addr.is_some()
                                || props.initial_asset == Some(PaymentAsset::BchSats)
                                || (cfg!(feature = "bch") && user_bch_enabled);
                            let has_bolt12_offer = !bolt12_offers.read().is_empty();
                            let show_onchain_btc_chip = recipient_taproot_addr.is_some();
                            let other_generic_targets: Vec<_> = generic_targets
                                .iter()
                                .filter(|t| {
                                    !(show_scruple_chip && t.payto_type == "scruple")
                                        && !(show_bch_chip && t.payto_type == "bitcoincash")
                                })
                                .cloned()
                                .collect();
                            if other_generic_targets.is_empty()
                                && !show_scruple_chip
                                && !show_bch_chip
                                && !has_bolt12_offer
                                && !show_onchain_btc_chip
                            {
                                rsx! {}
                            } else {
                                #[cfg(feature = "scruple")]
                                let is_scruple_active = *scruple_mode.read();
                                #[cfg(not(feature = "scruple"))]
                                let is_scruple_active = false;
                                let is_bch_active = *bch_mode.read();
                                let is_bolt12_active = *bolt12_mode.read();
                                let is_onchain_btc_active = *onchain_btc_mode.read();
                                rsx! {
                                    div { class: "flex flex-wrap gap-2 mb-2",
                                        button {
                                            class: if selected_payto.read().is_none()
                                                && !is_scruple_active
                                                && !is_bch_active
                                                && !is_bolt12_active
                                                && !is_onchain_btc_active
                                            {
                                                "px-3 py-1.5 rounded-full bg-primary text-primary-foreground text-sm font-medium cursor-pointer"
                                            } else {
                                                "px-3 py-1.5 rounded-full border border-border text-sm hover:bg-accent cursor-pointer"
                                            },
                                            r#type: "button",
                                            onclick: move |_| {
                                                user_selected_tab.set(true);
                                                selected_payto.set(None);
                                                #[cfg(feature = "scruple")]
                                                scruple_mode.set(false);
                                                bch_mode.set(false);
                                                bolt12_mode.set(false);
                                                onchain_btc_mode.set(false);
                                            },
                                            "₿ Bitcoin"
                                        }
                                        if has_bolt12_offer {
                                            button {
                                                class: if is_bolt12_active {
                                                    "px-3 py-1.5 rounded-full bg-amber-600 text-white text-sm font-medium cursor-pointer"
                                                } else {
                                                    "px-3 py-1.5 rounded-full border border-amber-500/40 text-amber-700 dark:text-amber-300 text-sm hover:bg-amber-500/10 cursor-pointer"
                                                },
                                                r#type: "button",
                                                onclick: move |_| {
                                                    user_selected_tab.set(true);
                                                    selected_payto.set(None);
                                                    #[cfg(feature = "scruple")]
                                                    scruple_mode.set(false);
                                                    bch_mode.set(false);
                                                    onchain_btc_mode.set(false);
                                                    bolt12_mode.set(true);
                                                    bolt12_error.set(None);
                                                    bolt12_notice.set(None);
                                                },
                                                "⚡ BOLT12 Offer"
                                            }
                                        }
                                        if show_onchain_btc_chip {
                                            button {
                                                class: if is_onchain_btc_active {
                                                    "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full bg-orange-600 text-white text-sm font-medium cursor-pointer"
                                                } else {
                                                    "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full border border-orange-500/40 text-orange-700 dark:text-orange-300 text-sm hover:bg-orange-500/10 cursor-pointer"
                                                },
                                                r#type: "button",
                                                onclick: move |_| {
                                                    user_selected_tab.set(true);
                                                    selected_payto.set(None);
                                                    #[cfg(feature = "scruple")]
                                                    scruple_mode.set(false);
                                                    bch_mode.set(false);
                                                    bolt12_mode.set(false);
                                                    onchain_btc_mode.set(true);
                                                    #[cfg(feature = "btc")]
                                                    {
                                                        onchain_error.set(None);
                                                        onchain_preview.set(None);
                                                    }
                                                },
                                                crate::components::icons::BitcoinIcon { class: "w-3.5 h-3.5".to_string() }
                                                "On-Chain BTC"
                                            }
                                        }
                                        if show_scruple_chip {
                                            button {
                                                class: if is_scruple_active {
                                                    "px-3 py-1.5 rounded-full bg-teal-600 text-white text-sm font-medium cursor-pointer"
                                                } else {
                                                    "px-3 py-1.5 rounded-full border border-teal-500/40 text-teal-700 dark:text-teal-300 text-sm hover:bg-teal-500/10 cursor-pointer"
                                                },
                                                r#type: "button",
                                                onclick: move |_| {
                                                    user_selected_tab.set(true);
                                                    selected_payto.set(None);
                                                    bch_mode.set(false);
                                                    bolt12_mode.set(false);
                                                    onchain_btc_mode.set(false);
                                                    #[cfg(feature = "scruple")]
                                                    {
                                                        scruple_mode.set(true);
                                                        scruple_error.set(None);
                                                    }
                                                },
                                                "℈ Scruple"
                                            }
                                        }
                                        if show_bch_chip {
                                            button {
                                                class: if is_bch_active {
                                                    "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full bg-emerald-600 text-white text-sm font-medium cursor-pointer"
                                                } else {
                                                    "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full border border-emerald-500/40 text-emerald-700 dark:text-emerald-300 text-sm hover:bg-emerald-500/10 cursor-pointer"
                                                },
                                                r#type: "button",
                                                onclick: move |_| {
                                                    user_selected_tab.set(true);
                                                    selected_payto.set(None);
                                                    #[cfg(feature = "scruple")]
                                                    scruple_mode.set(false);
                                                    bolt12_mode.set(false);
                                                    onchain_btc_mode.set(false);
                                                    bch_mode.set(true);
                                                    #[cfg(feature = "bch")]
                                                    bch_error.set(None);
                                                },
                                                crate::components::icons::BchIcon { class: "w-3.5 h-3.5".to_string() }
                                                "Bitcoin Cash"
                                            }
                                        }
                                        for target in other_generic_targets.iter() {
                                            {
                                                let target = target.clone();
                                                let selected = selected_payto
                                                    .read()
                                                    .as_ref()
                                                    .is_some_and(|s| *s == target);
                                                rsx! {
                                                    button {
                                                        key: "{target.payto_type}:{target.address}",
                                                        class: if selected {
                                                            "px-3 py-1.5 rounded-full bg-primary text-primary-foreground text-sm font-medium cursor-pointer"
                                                        } else {
                                                            "px-3 py-1.5 rounded-full border border-border text-sm hover:bg-accent cursor-pointer"
                                                        },
                                                        r#type: "button",
                                                        onclick: move |_| {
                                                            user_selected_tab.set(true);
                                                            #[cfg(feature = "scruple")]
                                                            scruple_mode.set(false);
                                                            bch_mode.set(false);
                                                            bolt12_mode.set(false);
                                                            onchain_btc_mode.set(false);
                                                            selected_payto.set(Some(target.clone()));
                                                        },
                                                        "{crate::utils::nips::nipa3::label_for(&target)}"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    {
                        #[cfg(feature = "scruple")]
                        let scruple_tab_open = !props.lightning_only && *scruple_mode.read();
                        #[cfg(not(feature = "scruple"))]
                        let scruple_tab_open = false;

                        let bch_tab_open = !props.lightning_only && *bch_mode.read();
                        let bolt12_tab_open = !props.lightning_only && *bolt12_mode.read();
                        let onchain_btc_tab_open = !props.lightning_only && *onchain_btc_mode.read();

                        if bolt12_tab_open {
                            let offers_list = bolt12_offers.read().clone();
                            let active_idx = (*selected_bolt12_idx.read())
                                .min(offers_list.len().saturating_sub(1));
                            let active_offer = offers_list.get(active_idx).cloned();
                            if let Some(offer_str) = active_offer {
                                let decoded_summary =
                                    nostrblue_protocol::nips::bolt12::decode_mainnet_bolt12_offer(
                                        &offer_str,
                                    )
                                    .ok();
                                let fixed_offer_msat =
                                    decoded_summary.as_ref().and_then(|s| s.amount_msat);
                                let offer_desc = decoded_summary
                                    .as_ref()
                                    .and_then(|s| s.description.clone());
                                let effective_sats = fixed_offer_msat
                                    .map(|m| (m / 1_000).max(1))
                                    .unwrap_or_else(|| *zap_amount.read());
                                let nwc_bolt12_ready = nwc_store::supports_bolt12_pay_tracked();
                                #[cfg(feature = "cashu")]
                                let cashu_bolt12_port =
                                    nostrblue_core::lifecycle::cashu_bolt12_pay_port();
                                #[cfg(feature = "cashu")]
                                let cashu_bolt12_ready = cashu_bolt12_port
                                    .as_ref()
                                    .is_some_and(|p| p.has_spendable_balance());
                                let offer_for_nwc = offer_str.clone();
                                #[cfg(feature = "cashu")]
                                let offer_for_cashu = offer_str.clone();
                                let rpk_b12 = recipient_pubkey_for_bolt12.clone();
                                let eid_b12 = event_id_for_bolt12.clone();
                                let coord_b12 = target_coordinate_for_bolt12.clone();
                                let kind_b12 = target_kind_for_bolt12;
                                let relays_b12 = relay_hints_for_bolt12.clone();
                                let toast_b12 = toast;
                                #[cfg(feature = "cashu")]
                                let toast_b12_cashu = toast;

                                rsx! {
                                    div { class: "space-y-4",
                                        div { class: "rounded-lg border border-amber-500/30 bg-amber-500/10 p-3 space-y-1",
                                            div { class: "flex items-center justify-between gap-2",
                                                span { class: "text-xs font-semibold text-amber-700 dark:text-amber-300",
                                                    "⚡ NIP-B1 BOLT12 Offer"
                                                }
                                                span { class: "text-[11px] text-muted-foreground",
                                                    "Static Lightning offer (kind:10058)"
                                                }
                                            }
                                            if let Some(ref desc) = offer_desc {
                                                p { class: "text-xs text-foreground/90 break-words", "{desc}" }
                                            }
                                            if offers_list.len() > 1 {
                                                div { class: "flex flex-wrap gap-1.5 pt-1",
                                                    for idx in 0..offers_list.len() {
                                                        button {
                                                            key: "b12-offer-opt-{idx}",
                                                            r#type: "button",
                                                            class: if idx == active_idx {
                                                                "px-2 py-0.5 rounded-md bg-amber-600 text-white text-[11px] font-semibold cursor-pointer"
                                                            } else {
                                                                "px-2 py-0.5 rounded-md border border-border text-[11px] text-muted-foreground hover:text-foreground cursor-pointer"
                                                            },
                                                            onclick: move |_| {
                                                                selected_bolt12_idx.set(idx);
                                                                bolt12_error.set(None);
                                                                bolt12_notice.set(None);
                                                            },
                                                            "Offer #{idx + 1}"
                                                        }
                                                    }
                                                }
                                            }
                                        }

                                        if let Some(ref err) = *bolt12_error.read() {
                                            div { class: "bg-destructive/10 border border-destructive/25 text-destructive p-3 rounded text-xs break-words",
                                                "{err}"
                                            }
                                        }
                                        if let Some(ref notice) = *bolt12_notice.read() {
                                            div { class: "rounded-lg border border-emerald-500/30 bg-emerald-500/10 p-3 space-y-2 text-xs text-emerald-800 dark:text-emerald-200",
                                                p { "{notice}" }
                                                button {
                                                    r#type: "button",
                                                    class: "px-3 py-1 rounded bg-emerald-600 text-white font-medium hover:bg-emerald-700 cursor-pointer",
                                                    onclick: move |_| notify_success(),
                                                    "Done"
                                                }
                                            }
                                        }

                                        if fixed_offer_msat.is_some() {
                                            div { class: "rounded-lg border border-border bg-muted/40 px-3 py-2 flex items-center justify-between text-xs",
                                                span { class: "text-muted-foreground", "Fixed offer amount" }
                                                span { class: "font-mono font-semibold text-foreground",
                                                    "{effective_sats} sats"
                                                }
                                            }
                                        } else {
                                            div { class: "space-y-2",
                                                label { class: "block text-sm font-medium", "Select Amount (sats)" }
                                                div { class: "grid grid-cols-3 gap-2",
                                                    for amount in crate::services::payments::quick_zap::current_zap_presets_tracked() {
                                                        {
                                                            let out_of_range = validate_zap_amount(amount, props.min_amount, props.max_amount).is_err();
                                                            rsx! {
                                                                button {
                                                                    key: "b12-preset-{amount}",
                                                                    r#type: "button",
                                                                    disabled: out_of_range,
                                                                    class: if out_of_range {
                                                                        "px-3 py-2 rounded bg-muted text-muted-foreground/50 cursor-not-allowed text-sm"
                                                                    } else if *zap_amount.read() == amount {
                                                                        "px-3 py-2 rounded bg-amber-600 text-white font-medium text-sm cursor-pointer"
                                                                    } else {
                                                                        "px-3 py-2 rounded bg-secondary text-secondary-foreground hover:bg-secondary/80 text-sm cursor-pointer"
                                                                    },
                                                                    onclick: move |_| {
                                                                        if !out_of_range {
                                                                            custom_amount.set(String::new());
                                                                            zap_amount.set(amount);
                                                                            bolt12_error.set(None);
                                                                        }
                                                                    },
                                                                    "{amount}"
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                                div { class: "flex items-center gap-2",
                                                    input {
                                                        class: "flex-1 px-3 py-2 bg-background border border-border rounded text-sm",
                                                        r#type: "number",
                                                        min: props.min_amount.unwrap_or(1).max(1).to_string(),
                                                        max: props.max_amount.map(|m| m.to_string()).unwrap_or_default(),
                                                        placeholder: "Custom amount",
                                                        value: "{custom_amount}",
                                                        oninput: move |e| {
                                                            custom_amount.set(e.value());
                                                            if let Ok(amt) = e.value().parse::<u64>() {
                                                                zap_amount.set(amt);
                                                                bolt12_error.set(validate_zap_amount(amt, props.min_amount, props.max_amount).err());
                                                            }
                                                        },
                                                    }
                                                    span { class: "text-sm text-muted-foreground", "sats" }
                                                }
                                            }
                                        }

                                        if nwc_bolt12_ready {
                                            div { class: "space-y-2.5",
                                                div { class: "flex items-center gap-2",
                                                    button {
                                                        r#type: "button",
                                                        class: if !*bolt12_anonymous.read() {
                                                            "flex-1 px-3 py-1.5 rounded-lg bg-primary text-primary-foreground text-xs font-medium cursor-pointer"
                                                        } else {
                                                            "flex-1 px-3 py-1.5 rounded-lg border border-border text-xs text-muted-foreground hover:bg-accent cursor-pointer"
                                                        },
                                                        onclick: move |_| bolt12_anonymous.set(false),
                                                        "Public BOLT12 Zap"
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        class: if *bolt12_anonymous.read() {
                                                            "flex-1 px-3 py-1.5 rounded-lg bg-primary text-primary-foreground text-xs font-medium cursor-pointer"
                                                        } else {
                                                            "flex-1 px-3 py-1.5 rounded-lg border border-border text-xs text-muted-foreground hover:bg-accent cursor-pointer"
                                                        },
                                                        onclick: move |_| bolt12_anonymous.set(true),
                                                        "Anonymous Zap"
                                                    }
                                                }
                                                textarea {
                                                    class: "w-full px-3 py-2 bg-background border border-border rounded resize-none text-sm",
                                                    rows: 2,
                                                    placeholder: "Add a message with your BOLT12 zap (optional)...",
                                                    value: "{zap_message}",
                                                    oninput: move |e| zap_message.set(e.value()),
                                                }
                                                button {
                                                    r#type: "button",
                                                    disabled: *bolt12_sending.read() || *bolt12_ambiguous_locked.read() || effective_sats == 0,
                                                    class: "w-full bg-amber-600 hover:bg-amber-700 text-white px-4 py-2.5 rounded-lg font-medium text-sm transition disabled:opacity-50 cursor-pointer",
                                                    onclick: move |_| {
                                                        if *bolt12_sending.peek() || *bolt12_ambiguous_locked.peek() {
                                                            return;
                                                        }
                                                        let offer_val = offer_for_nwc.clone();
                                                        let rpk_str = rpk_b12.clone();
                                                        let eid_opt = eid_b12.clone();
                                                        let coord_opt = coord_b12.clone();
                                                        let hints_opt = relays_b12.clone();
                                                        let comment_str = zap_message.peek().clone();
                                                        let anon = *bolt12_anonymous.peek();
                                                        let amount_msats = fixed_offer_msat
                                                            .unwrap_or_else(|| {
                                                                zap_amount.peek().saturating_mul(1_000)
                                                            });
                                                        if amount_msats == 0 {
                                                            bolt12_error.set(Some("Amount must be greater than zero".to_string()));
                                                            return;
                                                        }
                                                        bolt12_sending.set(true);
                                                        bolt12_error.set(None);
                                                        bolt12_notice.set(None);
                                                        spawn(async move {
                                                            let Ok(recipient_pk) = PublicKey::parse(&rpk_str) else {
                                                                bolt12_error.set(Some("Invalid recipient public key".to_string()));
                                                                bolt12_sending.set(false);
                                                                return;
                                                            };
                                                            // NIP-B1 requires `e` XOR `a` target binding.
                                                            let parsed_coord = coord_opt
                                                                .as_deref()
                                                                .and_then(|c| nostr::nips::nip01::Coordinate::parse(c).ok());
                                                            let parsed_eid = if parsed_coord.is_some() {
                                                                None
                                                            } else {
                                                                eid_opt.as_deref().and_then(|e| EventId::parse(e).ok())
                                                            };
                                                            let relays: Vec<String> =
                                                                collect_zap_relays(hints_opt.as_ref())
                                                                    .await
                                                                    .into_iter()
                                                                    .map(|r| r.to_string())
                                                                    .collect();
                                                            let params = nwc_store::Bolt12ZapRequestParams {
                                                                recipient_pubkey: recipient_pk,
                                                                offer: offer_val,
                                                                amount_msats,
                                                                target_event_id: parsed_eid,
                                                                target_coordinate: parsed_coord,
                                                                target_kind: kind_b12,
                                                                comment: comment_str,
                                                                anonymous: anon,
                                                                relays,
                                                            };
                                                            match nwc_store::execute_bolt12_zap_via_nwc(params).await {
                                                                Ok(nwc_store::Bolt12ZapExecutionOutcome::VerifiedZapPublished { .. }) => {
                                                                    bolt12_sending.set(false);
                                                                    zap_sent(&toast_b12, "NWC BOLT12");
                                                                    notify_success();
                                                                }
                                                                Ok(nwc_store::Bolt12ZapExecutionOutcome::SettledWithoutVerifiedProof { degraded_reason, .. }) => {
                                                                    bolt12_sending.set(false);
                                                                    bolt12_notice.set(Some(format!(
                                                                        "Payment settled via NWC BOLT12, but no public kind:9736 zap receipt was published ({degraded_reason})."
                                                                    )));
                                                                    toast_b12.success(
                                                                        "BOLT12 payment sent".to_string(),
                                                                        ToastOptions::new()
                                                                            .description("Settled without public zap receipt proof.")
                                                                            .duration(Duration::from_secs(3))
                                                                            .permanent(false),
                                                                    );
                                                                }
                                                                Ok(nwc_store::Bolt12ZapExecutionOutcome::Ambiguous { reason }) => {
                                                                    bolt12_ambiguous_locked.set(true);
                                                                    bolt12_sending.set(false);
                                                                    bolt12_error.set(Some(format!(
                                                                        "Payment status uncertain — do NOT retry before checking your NWC wallet: {reason}"
                                                                    )));
                                                                }
                                                                Err(e) => {
                                                                    bolt12_sending.set(false);
                                                                    bolt12_error.set(Some(e));
                                                                }
                                                            }
                                                        });
                                                    },
                                                    if *bolt12_ambiguous_locked.read() {
                                                        "Payment status uncertain — check wallet"
                                                    } else if *bolt12_sending.read() {
                                                        "⚡ Paying BOLT12 via NWC…"
                                                    } else {
                                                        "⚡ Zap {effective_sats} sats via NWC BOLT12"
                                                    }
                                                }
                                            }
                                        }

                                        {
                                            #[cfg(feature = "cashu")]
                                            {
                                                if let Some(port) = cashu_bolt12_port
                                                    && cashu_bolt12_ready
                                                {
                                                    let offer_c = offer_for_cashu.clone();
                                                    let amount_msat_c = if fixed_offer_msat.is_some() {
                                                        None
                                                    } else {
                                                        Some(effective_sats.saturating_mul(1_000))
                                                    };
                                                    rsx! {
                                                        div { class: "rounded-lg border border-border bg-muted/30 p-3 space-y-2",
                                                            button {
                                                                r#type: "button",
                                                                disabled: *bolt12_sending.read() || *bolt12_ambiguous_locked.read() || effective_sats == 0,
                                                                class: "w-full bg-secondary hover:bg-secondary/80 text-secondary-foreground px-4 py-2 rounded-lg font-medium text-xs transition disabled:opacity-50 cursor-pointer",
                                                                onclick: move |_| {
                                                                    if *bolt12_sending.peek() || *bolt12_ambiguous_locked.peek() {
                                                                        return;
                                                                    }
                                                                    let port_c = port.clone();
                                                                    let off = offer_c.clone();
                                                                    bolt12_sending.set(true);
                                                                    bolt12_error.set(None);
                                                                    bolt12_notice.set(None);
                                                                    spawn(async move {
                                                                        match port_c.pay_bolt12_non_zap(off, amount_msat_c).await {
                                                                            Ok(receipt) => {
                                                                                bolt12_sending.set(false);
                                                                                let paid_sats = if receipt.amount_sats > 0 {
                                                                                    receipt.amount_sats
                                                                                } else {
                                                                                    effective_sats
                                                                                };
                                                                                let toast_title = if receipt.fee_paid_sats > 0 {
                                                                                    format!(
                                                                                        "Paid {paid_sats} sats via Cashu BOLT12 (+{} sat fee)",
                                                                                        receipt.fee_paid_sats
                                                                                    )
                                                                                } else {
                                                                                    format!("Paid {paid_sats} sats via Cashu BOLT12")
                                                                                };
                                                                                toast_b12_cashu.success(
                                                                                    toast_title,
                                                                                    ToastOptions::new()
                                                                                        .description("Private BOLT12 payment — no public zap receipt")
                                                                                        .duration(Duration::from_secs(3))
                                                                                        .permanent(false),
                                                                                );
                                                                                notify_success();
                                                                            }
                                                                            Err(e) => {
                                                                                let lower = e.to_ascii_lowercase();
                                                                                if lower.contains("ambiguous") || lower.contains("uncertain") || lower.contains("in-flight") || lower.contains("in flight") {
                                                                                    bolt12_ambiguous_locked.set(true);
                                                                                }
                                                                                bolt12_sending.set(false);
                                                                                bolt12_error.set(Some(e));
                                                                            }
                                                                        }
                                                                    });
                                                                },
                                                                if *bolt12_sending.read() {
                                                                    "Paying via Cashu…"
                                                                } else {
                                                                    "Pay {effective_sats} sats via Cashu (NUT-25)"
                                                                }
                                                            }
                                                            p { class: "text-[11px] text-muted-foreground text-center",
                                                                "Private BOLT12 payment — no public zap receipt"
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
                                        }

                                        div { class: "pt-3 border-t border-border/60 flex flex-col items-center gap-2.5",
                                            p { class: "text-xs text-muted-foreground text-center",
                                                "Scan or copy this BOLT12 offer with any BOLT12-compatible wallet"
                                            }
                                            div { class: "p-2.5 bg-white rounded-xl border border-border",
                                                crate::components::qr_code::QrCodeSvg {
                                                    value: offer_str.clone(),
                                                    label: Some("BOLT12 Offer QR".to_string()),
                                                    class: Some("w-40 h-40".to_string()),
                                                }
                                            }
                                            div { class: "flex flex-wrap items-center justify-center gap-2",
                                                crate::components::copy_button::CopyButton {
                                                    value: offer_str.clone(),
                                                    label: Some("Copy BOLT12 Offer".to_string()),
                                                    icon: true,
                                                }
                                                {
                                                    #[cfg(feature = "external_payment_uris")]
                                                    {
                                                        let bip321_lno = format!("bitcoin:?lno={offer_str}");
                                                        rsx! {
                                                            a {
                                                                href: "{bip321_lno}",
                                                                class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg bg-secondary text-secondary-foreground hover:bg-secondary/80 text-xs font-medium transition",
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
                                    }
                                }
                            } else {
                                rsx! {
                                    p { class: "text-xs text-muted-foreground",
                                        "No mainnet BOLT12 offer found for this recipient."
                                    }
                                }
                            }
                        } else if onchain_btc_tab_open {
                            let taproot_addr = recipient_taproot_addr.clone().unwrap_or_default();
                            #[cfg(feature = "btc")]
                            {
                                let btc_port = nostrblue_core::lifecycle::btc_onchain_port();
                                let (funding_bal, nipbc_bal) = btc_port
                                    .as_ref()
                                    .map(|p| p.balances())
                                    .unwrap_or((None, None));
                                let current_mode = *onchain_wallet_mode.read();
                                let tiers = *onchain_fee_tiers.read();
                                let fee_choice = *onchain_fee_choice.read();
                                let active_fee_rate = match fee_choice {
                                    OnchainFeeTierChoice::Slow => tiers.slow_sat_vb,
                                    OnchainFeeTierChoice::Normal => tiers.normal_sat_vb,
                                    OnchainFeeTierChoice::Fast => tiers.fast_sat_vb,
                                    OnchainFeeTierChoice::Custom => onchain_custom_fee_rate
                                        .read()
                                        .trim()
                                        .parse::<f64>()
                                        .ok()
                                        .filter(|v| v.is_finite() && *v >= 1.0)
                                        .unwrap_or(tiers.normal_sat_vb),
                                };
                                let cur_amt = *onchain_amount_sats.read();
                                let planned_outputs_res = compute_onchain_zap_outputs(
                                    &split_recipients_for_onchain,
                                    &recipient_pubkey_for_onchain,
                                    cur_amt,
                                );
                                let wallet_has_any_balance =
                                    funding_bal.is_some() || nipbc_bal.is_some();
                                let preview_snapshot = onchain_preview.read().clone();
                                let port_for_preview = btc_port.clone();
                                let port_for_send = btc_port.clone();
                                let splits_for_preview = split_recipients_for_onchain.clone();
                                let splits_for_send = split_recipients_for_onchain.clone();
                                let rpk_for_preview = recipient_pubkey_for_onchain.clone();
                                let rpk_for_send = recipient_pubkey_for_onchain.clone();
                                let eid_for_send = event_id_for_onchain.clone();
                                let coord_for_send = target_coordinate_for_onchain.clone();
                                let hints_for_send = relay_hints_for_onchain.clone();
                                let toast_onchain = toast;

                                rsx! {
                                    div { class: "space-y-4",
                                        div { class: "rounded-lg border border-orange-500/30 bg-orange-500/10 p-3 space-y-1",
                                            div { class: "flex items-center justify-between gap-2",
                                                span { class: "text-xs font-semibold text-orange-700 dark:text-orange-300",
                                                    "₿ NIP-BC On-Chain Bitcoin Zap"
                                                }
                                                span { class: "text-[11px] text-muted-foreground",
                                                    "Deterministic P2TR (kind:8333)"
                                                }
                                            }
                                            p { class: "text-[11px] text-muted-foreground break-all font-mono",
                                                "{taproot_addr}"
                                            }
                                        }

                                        if let Some(ref err) = *onchain_error.read() {
                                            div { class: "bg-destructive/10 border border-destructive/25 text-destructive p-3 rounded text-xs break-words",
                                                "{err}"
                                            }
                                        }

                                        if btc_port.is_none() || !wallet_has_any_balance {
                                            div { class: "rounded-lg border border-border bg-muted/40 p-3 space-y-2",
                                                p { class: "text-xs text-muted-foreground",
                                                    "Enable or fund your self-custodial On-Chain BTC wallet to send directly from nostr.blue, or scan the recipient's Taproot QR below."
                                                }
                                                {
                                                    #[cfg(all(
                                                        feature = "btc",
                                                        any(
                                                            feature = "cashu",
                                                            feature = "scruple",
                                                            feature = "bch",
                                                            feature = "spark"
                                                        )
                                                    ))]
                                                    {
                                                        rsx! {
                                                            Link {
                                                                to: crate::routes::Route::WalletHub {
                                                                    asset: Some("btc".to_string()),
                                                                    wallet: Some("onchain".to_string()),
                                                                    tab: None,
                                                                    uri: None,
                                                                },
                                                                onclick: move |_| props.on_close.call(()),
                                                                class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg bg-orange-600 hover:bg-orange-700 text-white text-xs font-medium transition",
                                                                "Open On-Chain BTC Wallet"
                                                            }
                                                        }
                                                    }
                                                    #[cfg(not(all(
                                                        feature = "btc",
                                                        any(
                                                            feature = "cashu",
                                                            feature = "scruple",
                                                            feature = "bch",
                                                            feature = "spark"
                                                        )
                                                    )))]
                                                    {
                                                        rsx! {}
                                                    }
                                                }
                                            }
                                        }

                                        if btc_port.is_some() {
                                            // Segmented source switcher: Funding Key (SegWit bc1q..., default) ↔ NIP-BC (Taproot bc1p...)
                                            div { class: "space-y-1.5",
                                                label { class: "block text-xs font-medium text-muted-foreground",
                                                    "Source wallet"
                                                }
                                                div { class: "grid grid-cols-2 gap-1.5 p-1 rounded-lg bg-muted border border-border",
                                                    button {
                                                        r#type: "button",
                                                        class: if current_mode == settings_store::OnchainBtcWalletMode::FundingKey {
                                                            "px-2.5 py-1.5 rounded-md bg-background text-foreground shadow-2xs text-xs font-semibold cursor-pointer text-left"
                                                        } else {
                                                            "px-2.5 py-1.5 rounded-md text-muted-foreground hover:text-foreground text-xs font-medium cursor-pointer text-left"
                                                        },
                                                        onclick: move |_| {
                                                            onchain_wallet_mode.set(settings_store::OnchainBtcWalletMode::FundingKey);
                                                            onchain_preview.set(None);
                                                            onchain_error.set(None);
                                                        },
                                                        div { "Funding Key · SegWit" }
                                                        div { class: "text-[11px] font-mono text-muted-foreground tabular-nums",
                                                            match funding_bal {
                                                                Some(s) => format!("{s} sats"),
                                                                None => "Not initialized".to_string(),
                                                            }
                                                        }
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        class: if current_mode == settings_store::OnchainBtcWalletMode::NipBc {
                                                            "px-2.5 py-1.5 rounded-md bg-background text-foreground shadow-2xs text-xs font-semibold cursor-pointer text-left"
                                                        } else {
                                                            "px-2.5 py-1.5 rounded-md text-muted-foreground hover:text-foreground text-xs font-medium cursor-pointer text-left"
                                                        },
                                                        onclick: move |_| {
                                                            onchain_wallet_mode.set(settings_store::OnchainBtcWalletMode::NipBc);
                                                            onchain_preview.set(None);
                                                            onchain_error.set(None);
                                                        },
                                                        div { "NIP-BC · Taproot" }
                                                        div { class: "text-[11px] font-mono text-muted-foreground tabular-nums",
                                                            match nipbc_bal {
                                                                Some(s) => format!("{s} sats"),
                                                                None => "Not initialized".to_string(),
                                                            }
                                                        }
                                                    }
                                                }
                                            }

                                            // Amount presets & custom satoshi input
                                            div { class: "space-y-2",
                                                label { class: "block text-sm font-medium", "Amount (sats)" }
                                                div { class: "grid grid-cols-5 gap-1.5",
                                                    for preset in [1_000u64, 5_000, 21_000, 50_000, 100_000] {
                                                        button {
                                                            key: "onchain-preset-{preset}",
                                                            r#type: "button",
                                                            class: if cur_amt == preset {
                                                                "px-2 py-1.5 rounded bg-orange-600 text-white text-xs font-semibold cursor-pointer tabular-nums"
                                                            } else {
                                                                "px-2 py-1.5 rounded bg-secondary text-secondary-foreground hover:bg-secondary/80 text-xs cursor-pointer tabular-nums"
                                                            },
                                                            onclick: move |_| {
                                                                onchain_custom_amount.set(String::new());
                                                                onchain_amount_sats.set(preset);
                                                                onchain_preview.set(None);
                                                                onchain_error.set(None);
                                                            },
                                                            "{crate::utils::format_sats_compact(preset)}"
                                                        }
                                                    }
                                                }
                                                div { class: "flex items-center gap-2",
                                                    input {
                                                        class: "flex-1 px-3 py-2 bg-background border border-border rounded text-sm",
                                                        r#type: "number",
                                                        min: ONCHAIN_SINGLE_DUST_FLOOR_SATS.to_string(),
                                                        placeholder: "Custom sats (min 330)",
                                                        value: "{onchain_custom_amount}",
                                                        oninput: move |e| {
                                                            onchain_custom_amount.set(e.value());
                                                            if let Ok(amt) = e.value().parse::<u64>() {
                                                                onchain_amount_sats.set(amt);
                                                                onchain_preview.set(None);
                                                                onchain_error.set(None);
                                                            }
                                                        },
                                                    }
                                                    span { class: "text-sm text-muted-foreground", "sats" }
                                                }
                                            }

                                            // Multi-recipient split output breakdown or dust floor error
                                            match &planned_outputs_res {
                                                Ok(outs) if outs.len() > 1 => rsx! {
                                                    div { class: "rounded-lg border border-border bg-muted/40 p-2.5 space-y-1 text-xs",
                                                        div { class: "font-semibold text-foreground",
                                                            "On-Chain Split Outputs ({outs.len()} Taproot recipients · min {ONCHAIN_SPLIT_DUST_FLOOR_SATS} sats each)"
                                                        }
                                                        for (idx, out) in outs.iter().enumerate() {
                                                            div {
                                                                key: "onchain-split-{idx}",
                                                                class: "flex items-center justify-between gap-2 text-muted-foreground",
                                                                span { class: "font-mono truncate", "{out.taproot_address}" }
                                                                span { class: "font-mono text-foreground shrink-0 tabular-nums",
                                                                    "{out.amount_sats} sats"
                                                                }
                                                            }
                                                        }
                                                    }
                                                },
                                                Err(dust_err) => rsx! {
                                                    div { class: "rounded-lg border border-amber-500/30 bg-amber-500/10 p-2.5 text-xs text-amber-800 dark:text-amber-200",
                                                        "{dust_err}"
                                                    }
                                                },
                                                _ => rsx! {},
                                            }

                                            // Fee tier selector (Slow / Normal / Fast / Custom sat/vB)
                                            div { class: "space-y-1.5",
                                                label { class: "block text-xs font-medium text-muted-foreground",
                                                    "Network fee rate (sat/vB)"
                                                }
                                                div { class: "grid grid-cols-4 gap-1.5",
                                                    button {
                                                        r#type: "button",
                                                        class: if fee_choice == OnchainFeeTierChoice::Slow {
                                                            "px-2 py-1.5 rounded-lg bg-primary text-primary-foreground text-xs font-semibold cursor-pointer"
                                                        } else {
                                                            "px-2 py-1.5 rounded-lg border border-border text-xs text-muted-foreground hover:bg-accent cursor-pointer"
                                                        },
                                                        onclick: move |_| {
                                                            onchain_fee_choice.set(OnchainFeeTierChoice::Slow);
                                                            onchain_preview.set(None);
                                                        },
                                                        "Slow · {tiers.slow_sat_vb:.1}"
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        class: if fee_choice == OnchainFeeTierChoice::Normal {
                                                            "px-2 py-1.5 rounded-lg bg-primary text-primary-foreground text-xs font-semibold cursor-pointer"
                                                        } else {
                                                            "px-2 py-1.5 rounded-lg border border-border text-xs text-muted-foreground hover:bg-accent cursor-pointer"
                                                        },
                                                        onclick: move |_| {
                                                            onchain_fee_choice.set(OnchainFeeTierChoice::Normal);
                                                            onchain_preview.set(None);
                                                        },
                                                        "Normal · {tiers.normal_sat_vb:.1}"
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        class: if fee_choice == OnchainFeeTierChoice::Fast {
                                                            "px-2 py-1.5 rounded-lg bg-primary text-primary-foreground text-xs font-semibold cursor-pointer"
                                                        } else {
                                                            "px-2 py-1.5 rounded-lg border border-border text-xs text-muted-foreground hover:bg-accent cursor-pointer"
                                                        },
                                                        onclick: move |_| {
                                                            onchain_fee_choice.set(OnchainFeeTierChoice::Fast);
                                                            onchain_preview.set(None);
                                                        },
                                                        "Fast · {tiers.fast_sat_vb:.1}"
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        class: if fee_choice == OnchainFeeTierChoice::Custom {
                                                            "px-2 py-1.5 rounded-lg bg-primary text-primary-foreground text-xs font-semibold cursor-pointer"
                                                        } else {
                                                            "px-2 py-1.5 rounded-lg border border-border text-xs text-muted-foreground hover:bg-accent cursor-pointer"
                                                        },
                                                        onclick: move |_| {
                                                            onchain_fee_choice.set(OnchainFeeTierChoice::Custom);
                                                            onchain_preview.set(None);
                                                        },
                                                        "Custom"
                                                    }
                                                }
                                                if fee_choice == OnchainFeeTierChoice::Custom {
                                                    div { class: "flex items-center gap-2 pt-1",
                                                        input {
                                                            class: "w-28 px-2.5 py-1.5 bg-background border border-border rounded text-xs font-mono",
                                                            r#type: "number",
                                                            step: "0.5",
                                                            min: "1",
                                                            value: "{onchain_custom_fee_rate}",
                                                            oninput: move |e| {
                                                                onchain_custom_fee_rate.set(e.value());
                                                                onchain_preview.set(None);
                                                            },
                                                        }
                                                        span { class: "text-xs text-muted-foreground", "sat/vB" }
                                                    }
                                                }
                                            }

                                            textarea {
                                                class: "w-full px-3 py-2 bg-background border border-border rounded resize-none text-sm",
                                                rows: 2,
                                                placeholder: "Add a public comment for kind:8333 on-chain zap (optional)...",
                                                value: "{zap_message}",
                                                oninput: move |e| zap_message.set(e.value()),
                                            }

                                            if let Some(preview) = preview_snapshot {
                                                {
                                                    let preview_fee_sats = preview.fee_sats;
                                                    let preview_mode = preview.mode;
                                                    let preview_recipient_total = preview.recipient_total_sats;
                                                    let preview_vbytes = preview.vbytes;
                                                    let preview_eff_rate = preview.effective_fee_rate;
                                                    let preview_change_sats = preview.change_sats;
                                                    let preview_absorbed_dust = preview.absorbed_dust_sats;
                                                    rsx! {
                                                        div { class: "rounded-xl border border-orange-500/40 bg-card p-3.5 space-y-2.5",
                                                            div { class: "text-xs font-semibold text-foreground",
                                                                "Review On-Chain Transaction"
                                                            }
                                                            div { class: "space-y-1 text-xs",
                                                                div { class: "flex justify-between",
                                                                    span { class: "text-muted-foreground", "Recipient total" }
                                                                    span { class: "font-mono font-semibold tabular-nums",
                                                                        "{preview_recipient_total} sats"
                                                                    }
                                                                }
                                                                div { class: "flex justify-between",
                                                                    span { class: "text-muted-foreground", "Network fee" }
                                                                    span { class: "font-mono tabular-nums",
                                                                        "{preview_fee_sats} sats ({preview_vbytes} vB · {preview_eff_rate:.1} sat/vB)"
                                                                    }
                                                                }
                                                                div { class: "flex justify-between",
                                                                    span { class: "text-muted-foreground", "Change" }
                                                                    span { class: "font-mono tabular-nums",
                                                                        "{preview_change_sats} sats"
                                                                    }
                                                                }
                                                                if preview_absorbed_dust > 0 {
                                                                    div { class: "flex justify-between text-amber-700 dark:text-amber-300",
                                                                        span { "Absorbed dust (added to fee)" }
                                                                        span { class: "font-mono tabular-nums",
                                                                            "{preview_absorbed_dust} sats"
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                            div { class: "flex gap-2 pt-1",
                                                                button {
                                                                    r#type: "button",
                                                                    disabled: *onchain_sending.read() || *onchain_ambiguous_locked.read(),
                                                                    class: "px-3 py-2 rounded-lg bg-secondary text-secondary-foreground hover:bg-secondary/80 text-xs font-medium cursor-pointer disabled:opacity-50",
                                                                    onclick: move |_| onchain_preview.set(None),
                                                                    "Edit"
                                                                }
                                                                button {
                                                                    r#type: "button",
                                                                    disabled: *onchain_sending.read() || *onchain_ambiguous_locked.read(),
                                                                    class: "flex-1 px-4 py-2 rounded-lg bg-orange-600 hover:bg-orange-700 text-white text-xs font-semibold transition disabled:opacity-50 cursor-pointer",
                                                                    onclick: move |_| {
                                                                        if *onchain_sending.peek() || *onchain_ambiguous_locked.peek() {
                                                                            return;
                                                                        }
                                                                        let Some(port) = port_for_send.clone() else {
                                                                            return;
                                                                        };
                                                                        let approved_max_fee_sats = preview_fee_sats;
                                                                        let mode = preview_mode;
                                                                let fee_rate = active_fee_rate;
                                                                let amt = *onchain_amount_sats.peek();
                                                                let planned = match compute_onchain_zap_outputs(
                                                                    &splits_for_send,
                                                                    &rpk_for_send,
                                                                    amt,
                                                                ) {
                                                                    Ok(o) => o,
                                                                    Err(e) => {
                                                                        onchain_error.set(Some(e));
                                                                        return;
                                                                    }
                                                                };
                                                                let port_outputs: Vec<(String, u64)> = planned
                                                                    .iter()
                                                                    .map(|o| (o.taproot_address.clone(), o.amount_sats))
                                                                    .collect();
                                                                let comment = zap_message.peek().clone();
                                                                let eid_opt = eid_for_send.clone();
                                                                let coord_opt = coord_for_send.clone();
                                                                let relay_hint = hints_for_send
                                                                    .as_ref()
                                                                    .and_then(|r| r.first())
                                                                    .cloned();
                                                                onchain_sending.set(true);
                                                                onchain_error.set(None);
                                                                spawn(async move {
                                                                    match port
                                                                        .execute_onchain_send(
                                                                            mode,
                                                                            port_outputs,
                                                                            fee_rate,
                                                                            approved_max_fee_sats,
                                                                        )
                                                                        .await
                                                                    {
                                                                        Ok(outcome) => {
                                                                            if outcome.ambiguous {
                                                                                onchain_ambiguous_locked.set(true);
                                                                                onchain_sending.set(false);
                                                                                onchain_error.set(Some(format!(
                                                                                    "Broadcast outcome ambiguous for tx {}. Check your wallet/mempool before retrying.",
                                                                                    outcome.txid
                                                                                )));
                                                                                return;
                                                                            }
                                                                            // Publish NIP-BC kind:8333 announcement(s) when not using Silent Payments.
                                                                            if !outcome.uses_silent_payment
                                                                                && signer::get_signer().is_some()
                                                                            {
                                                                                for out in &planned {
                                                                                    let params = nostrblue_protocol::nips::nip_bc::OnchainZapParams {
                                                                                        txid: &outcome.txid,
                                                                                        recipient_pubkey: &out.recipient_pubkey,
                                                                                        amount_sats: out.amount_sats,
                                                                                        target_event_id: eid_opt.as_deref(),
                                                                                        target_relay_hint: relay_hint.as_deref(),
                                                                                        target_coordinate: coord_opt.as_deref(),
                                                                                        block_height: None,
                                                                                        spv_block_hash: None,
                                                                                        spv_proof_hex: None,
                                                                                        comment: &comment,
                                                                                    };
                                                                                    if let Ok(builder) = nostrblue_protocol::nips::nip_bc::build_onchain_zap_event_builder(&params) {
                                                                                        let _ = crate::stores::publish_queue::enqueue_builder(
                                                                                            builder,
                                                                                            crate::stores::publish_queue::types::QueueEventType::Other(
                                                                                                "On-Chain BTC Zap".to_string(),
                                                                                            ),
                                                                                        )
                                                                                        .await;
                                                                                    }
                                                                                }
                                                                            }
                                                                            let short_tx = if outcome.txid.len() >= 16 {
                                                                                format!(
                                                                                    "{}…{}",
                                                                                    &outcome.txid[..8],
                                                                                    &outcome.txid[outcome.txid.len() - 8..]
                                                                                )
                                                                            } else {
                                                                                outcome.txid.clone()
                                                                            };
                                                                            onchain_sending.set(false);
                                                                            toast_onchain.success(
                                                                                "On-Chain BTC Zap broadcast!".to_string(),
                                                                                ToastOptions::new()
                                                                                    .description(format!(
                                                                                        "Sent {} sats (tx {short_tx})",
                                                                                        outcome.recipient_total_sats
                                                                                    ))
                                                                                    .duration(Duration::from_secs(4))
                                                                                    .permanent(false),
                                                                            );
                                                                            notify_success();
                                                                        }
                                                                        Err(e) => {
                                                                            onchain_sending.set(false);
                                                                            onchain_error.set(Some(e));
                                                                        }
                                                                    }
                                                                });
                                                            },
                                                                    if *onchain_sending.read() {
                                                                        "Signing & Broadcasting…"
                                                                    } else {
                                                                        "Broadcast & Zap"
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            } else {
                                                button {
                                                    r#type: "button",
                                                    disabled: *onchain_previewing.read() || planned_outputs_res.is_err(),
                                                    class: "w-full bg-orange-600 hover:bg-orange-700 text-white px-4 py-2.5 rounded-lg font-medium text-sm transition disabled:opacity-50 cursor-pointer",
                                                    onclick: move |_| {
                                                        if *onchain_previewing.peek() {
                                                            return;
                                                        }
                                                        let Some(port) = port_for_preview.clone() else {
                                                            return;
                                                        };
                                                        let mode = *onchain_wallet_mode.peek();
                                                        let amt = *onchain_amount_sats.peek();
                                                        let planned = match compute_onchain_zap_outputs(
                                                            &splits_for_preview,
                                                            &rpk_for_preview,
                                                            amt,
                                                        ) {
                                                            Ok(o) => o,
                                                            Err(e) => {
                                                                onchain_error.set(Some(e));
                                                                return;
                                                            }
                                                        };
                                                        let port_outputs: Vec<(String, u64)> = planned
                                                            .into_iter()
                                                            .map(|o| (o.taproot_address, o.amount_sats))
                                                            .collect();
                                                        let fee_rate = active_fee_rate;
                                                        onchain_previewing.set(true);
                                                        onchain_error.set(None);
                                                        spawn(async move {
                                                            match port
                                                                .preview_onchain_send(
                                                                    mode,
                                                                    port_outputs,
                                                                    fee_rate,
                                                                )
                                                                .await
                                                            {
                                                                Ok(prev) => {
                                                                    onchain_preview.set(Some(prev));
                                                                    onchain_previewing.set(false);
                                                                }
                                                                Err(e) => {
                                                                    onchain_error.set(Some(e));
                                                                    onchain_previewing.set(false);
                                                                }
                                                            }
                                                        });
                                                    },
                                                    if *onchain_previewing.read() {
                                                        "Building Preview…"
                                                    } else {
                                                        "Review & Preview Transaction"
                                                    }
                                                }
                                            }
                                        }

                                        div { class: "pt-3 border-t border-border/60 flex flex-col items-center gap-2.5",
                                            p { class: "text-xs text-muted-foreground text-center",
                                                "Or scan recipient's deterministic NIP-BC Taproot address"
                                            }
                                            div { class: "p-2.5 bg-white rounded-xl border border-border",
                                                crate::components::qr_code::QrCodeSvg {
                                                    value: taproot_addr.clone(),
                                                    label: Some("Recipient NIP-BC Taproot QR".to_string()),
                                                    class: Some("w-40 h-40".to_string()),
                                                }
                                            }
                                            div { class: "flex flex-wrap items-center justify-center gap-2",
                                                crate::components::copy_button::CopyButton {
                                                    value: taproot_addr.clone(),
                                                    label: Some("Copy Taproot Address".to_string()),
                                                    icon: true,
                                                }
                                                {
                                                    #[cfg(feature = "external_payment_uris")]
                                                    {
                                                        let btc_uri = format!("bitcoin:{taproot_addr}");
                                                        rsx! {
                                                            a {
                                                                href: "{btc_uri}",
                                                                class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg bg-secondary text-secondary-foreground hover:bg-secondary/80 text-xs font-medium transition",
                                                                "Open in Bitcoin Wallet"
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
                                    }
                                }
                            }
                            #[cfg(not(feature = "btc"))]
                            {
                                rsx! {
                                    div { class: "space-y-4",
                                        div { class: "rounded-lg border border-orange-500/30 bg-orange-500/10 p-3 space-y-1",
                                            div { class: "text-xs font-semibold text-orange-700 dark:text-orange-300",
                                                "₿ NIP-BC Taproot Address"
                                            }
                                            p { class: "text-[11px] text-muted-foreground",
                                                "Scan or copy this deterministic Taproot address from any external Bitcoin wallet."
                                            }
                                        }
                                        div { class: "flex flex-col items-center gap-3 py-2",
                                            div { class: "p-2.5 bg-white rounded-xl border border-border",
                                                crate::components::qr_code::QrCodeSvg {
                                                    value: taproot_addr.clone(),
                                                    label: Some("Recipient NIP-BC Taproot QR".to_string()),
                                                    class: Some("w-44 h-44".to_string()),
                                                }
                                            }
                                            p { class: "text-xs font-mono text-muted-foreground break-all text-center px-2",
                                                "{taproot_addr}"
                                            }
                                            crate::components::copy_button::CopyButton {
                                                value: taproot_addr.clone(),
                                                label: Some("Copy Taproot Address".to_string()),
                                                icon: true,
                                            }
                                        }
                                    }
                                }
                            }
                        } else if bch_tab_open {
                            use nostrblue_protocol::bch_tips::{
                                format_bch_auto, format_bch_sats_exact, normalize_cashaddr,
                                parse_bch_to_sats, BCH_DUST_FLOOR_SATS,
                            };
                            use nostrblue_protocol::bch_uri::format_bch_payment_uri;
                            use crate::services::payments::btc_price;

                            let nipa3_bch = payto_targets
                                .read()
                                .iter()
                                .find(|t| t.payto_type == "bitcoincash")
                                .map(|t| t.address.clone());
                            let kind0_bch = crate::stores::profiles::get_cached_profile(
                                &recipient_pubkey_for_bch,
                            )
                            .and_then(|p| p.bch_address);
                            #[cfg(feature = "bch")]
                            let resolved_bch_addr = bch_recipient_info
                                .read()
                                .as_ref()
                                .and_then(|i| i.primary_address())
                                .map(str::to_string)
                                .or(nipa3_bch)
                                .or(kind0_bch)
                                .and_then(|raw| normalize_cashaddr(&raw).ok());
                            #[cfg(not(feature = "bch"))]
                            let resolved_bch_addr = nipa3_bch
                                .or(kind0_bch)
                                .and_then(|raw| normalize_cashaddr(&raw).ok());

                            let is_self_tip = crate::stores::auth_store::get_pubkey()
                                .is_some_and(|me| me.eq_ignore_ascii_case(&recipient_pubkey_for_bch));

                            let fiat_currency = {
                                let cur = settings_store::SETTINGS
                                    .read()
                                    .payments
                                    .display_currency
                                    .clone();
                                if cur.trim().is_empty() {
                                    "USD".to_string()
                                } else {
                                    cur.trim().to_ascii_uppercase()
                                }
                            };
                            let has_fiat_rate = btc_price::get_bch_price(&fiat_currency).is_some();

                            const FIAT_PRESETS: [f64; 6] = [0.01, 0.05, 0.10, 0.25, 1.0, 5.0];
                            const SAT_PRESETS: [(u64, &str); 6] = [
                                (1_000, "1k sats"),
                                (5_000, "5k sats"),
                                (10_000, "10k sats"),
                                (50_000, "50k sats"),
                                (100_000, "100k sats"),
                                (500_000, "500k sats"),
                            ];

                            #[cfg(feature = "bch")]
                            let (bch_terms_ok, bch_wallet_ready, bch_spendable) = {
                                use crate::stores::bch::BchWalletStoreStoreExt;
                                let wallet_store = bch::BCH_WALLET.resolve();
                                let terms_ok = wallet_store
                                    .terms_accepted()
                                    .read()
                                    .unwrap_or(false)
                                    || crate::stores::onboarding::has_accepted_app_terms();
                                let ready = *wallet_store.status().read()
                                    == bch::BchWalletStatus::Ready;
                                (terms_ok, ready, *wallet_store.spendable_sats().read())
                            };
                            #[cfg(not(feature = "bch"))]
                            let (_bch_terms_ok, bch_wallet_ready, bch_spendable) = (false, false, 0u64);

                            let cur_sats = *bch_amount_sats.read();
                            let cur_fiat_str = btc_price::bch_sats_to_fiat(cur_sats, &fiat_currency)
                                .map(|v| nostrblue_protocol::nip99_commerce::format_market_price_compact(v, &fiat_currency));
                            let dynamic_bip21_uri = resolved_bch_addr.as_deref().map(|addr| {
                                format_bch_payment_uri(
                                    addr,
                                    (cur_sats >= BCH_DUST_FLOOR_SATS).then_some(cur_sats),
                                    None,
                                )
                                .unwrap_or_else(|_| addr.to_string())
                            });

                            rsx! {
                                div { class: "space-y-4",
                                    // Recipient BCH status banner + inline balance
                                    if let Some(ref addr) = resolved_bch_addr {
                                        div { class: "rounded-xl border border-emerald-500/30 bg-emerald-500/10 p-3 text-xs text-emerald-800 dark:text-emerald-200 flex flex-wrap items-center justify-between gap-2",
                                            div { class: "min-w-0 space-y-0.5",
                                                p { class: "font-semibold", "✓ Recipient accepts Bitcoin Cash (BCH) tips" }
                                                p { class: "font-mono text-[11px] opacity-85 truncate", "{addr}" }
                                            }
                                            if bch_wallet_ready {
                                                div { class: "text-right shrink-0",
                                                    p { class: "font-mono font-semibold tabular-nums",
                                                        "Wallet: {format_bch_auto(bch_spendable)}"
                                                    }
                                                    if let Some(bal_fiat) = btc_price::bch_sats_to_fiat(bch_spendable, &fiat_currency) {
                                                        p { class: "text-[11px] opacity-80 tabular-nums",
                                                            "≈ {nostrblue_protocol::nip99_commerce::format_market_price_compact(bal_fiat, &fiat_currency)}"
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    } else {
                                        div { class: "rounded-xl border border-border bg-muted/40 p-3.5 text-xs text-muted-foreground flex flex-wrap items-center justify-between gap-2",
                                            span {
                                                {
                                                    #[cfg(feature = "bch")]
                                                    {
                                                        if *bch_loading_addr.read() {
                                                            "Looking up recipient's Bitcoin Cash address (NIP-A3 / kind:30078 / kind:0)…"
                                                        } else {
                                                            "Recipient has not published a Bitcoin Cash address yet."
                                                        }
                                                    }
                                                    #[cfg(not(feature = "bch"))]
                                                    {
                                                        "Recipient has not published a Bitcoin Cash address yet."
                                                    }
                                                }
                                            }
                                            {
                                                #[cfg(feature = "bch")]
                                                {
                                                    let pk_refresh = recipient_pubkey_for_bch.clone();
                                                    rsx! {
                                                        button {
                                                            r#type: "button",
                                                            disabled: *bch_loading_addr.read(),
                                                            class: "px-2.5 py-1 rounded-lg border border-border bg-background hover:bg-accent text-foreground text-[11px] font-medium cursor-pointer disabled:opacity-50",
                                                            onclick: move |_| {
                                                                let pk = pk_refresh.clone();
                                                                let ver = bch_addr_guard.bump();
                                                                bch_loading_addr.set(true);
                                                                spawn(async move {
                                                                    let res = bch::fetch_recipient_bch_info(&pk, true).await;
                                                                    if bch_addr_guard.current() != ver {
                                                                        return;
                                                                    }
                                                                    bch_recipient_info.set(res);
                                                                    bch_loading_addr.set(false);
                                                                });
                                                            },
                                                            "Refresh"
                                                        }
                                                    }
                                                }
                                                #[cfg(not(feature = "bch"))]
                                                {
                                                    rsx! {}
                                                }
                                            }
                                        }
                                    }

                                    if is_self_tip {
                                        div { class: "rounded-xl border border-amber-500/35 bg-amber-500/10 px-3 py-2 text-xs text-amber-800 dark:text-amber-300",
                                            if cfg!(feature = "bch") {
                                                "You cannot send a BCH tip to your own account from this modal. Use Wallet → Bitcoin Cash to manage your own UTXOs."
                                            } else {
                                                "You cannot send a tip to your own account from this modal."
                                            }
                                        }
                                    }

                                    // Amount presets (fiat-first with dust & balance clamping, sat fallback offline)
                                    div { class: "space-y-2",
                                        div { class: "flex items-center justify-between",
                                            label { class: "block text-sm font-medium", "Select Amount (Bitcoin Cash)" }
                                            button {
                                                r#type: "button",
                                                class: "text-xs text-emerald-600 dark:text-emerald-400 hover:underline cursor-pointer",
                                                onclick: move |_| {
                                                    let prev = *bch_in_bch.peek();
                                                    let next = !prev;
                                                    let cur_text = bch_custom_input.peek().clone();
                                                    if !cur_text.trim().is_empty() {
                                                        let parsed_prev = if prev {
                                                            parse_bch_to_sats(&cur_text).ok().filter(|&s| s > 0)
                                                        } else {
                                                            cur_text
                                                                .trim()
                                                                .replace(',', "")
                                                                .parse::<u64>()
                                                                .ok()
                                                                .filter(|&s| s > 0)
                                                        };
                                                        if let Some(s) = parsed_prev {
                                                            let converted = if next {
                                                                nostrblue_protocol::bch_tips::format_bch_number_plain(s)
                                                            } else {
                                                                s.to_string()
                                                            };
                                                            bch_custom_input.set(converted);
                                                            bch_amount_sats.set(s);
                                                            bch_custom_error.set(None);
                                                        } else {
                                                            let parsed_next = if next {
                                                                parse_bch_to_sats(&cur_text).ok().filter(|&s| s > 0)
                                                            } else {
                                                                cur_text
                                                                    .trim()
                                                                    .replace(',', "")
                                                                    .parse::<u64>()
                                                                    .ok()
                                                                    .filter(|&s| s > 0)
                                                            };
                                                            if let Some(s) = parsed_next {
                                                                bch_amount_sats.set(s);
                                                                bch_custom_error.set(None);
                                                            } else {
                                                                bch_amount_sats.set(0);
                                                                bch_custom_error.set(Some(if next {
                                                                    "Enter a valid BCH amount (e.g. 0.001).".to_string()
                                                                } else {
                                                                    "Enter a whole number of sats (min 546).".to_string()
                                                                }));
                                                            }
                                                        }
                                                    }
                                                    bch_in_bch.set(next);
                                                },
                                                if *bch_in_bch.read() { "Input: BCH" } else { "Input: sats" }
                                            }
                                        }

                                        if has_fiat_rate {
                                            div { class: "grid grid-cols-3 gap-2",
                                                for fiat_val in FIAT_PRESETS {
                                                    {
                                                        let est_sats = btc_price::fiat_to_bch_sats(fiat_val, &fiat_currency).unwrap_or(0);
                                                        let below_dust = est_sats < BCH_DUST_FLOOR_SATS;
                                                        let over_bal = bch_wallet_ready && est_sats.saturating_add(250) > bch_spendable;
                                                        let disabled_chip = below_dust || over_bal;
                                                        let selected = cur_sats == est_sats && !disabled_chip;
                                                        let fiat_lbl = nostrblue_protocol::nip99_commerce::format_market_price_compact(fiat_val, &fiat_currency);
                                                        rsx! {
                                                            button {
                                                                key: "fiat-{fiat_lbl}",
                                                                r#type: "button",
                                                                disabled: disabled_chip,
                                                                title: if below_dust {
                                                                    "Below 546-sat BCH dust limit"
                                                                } else if over_bal {
                                                                    "Exceeds wallet spendable BCH balance"
                                                                } else {
                                                                    ""
                                                                },
                                                                class: if selected {
                                                                    "px-2.5 py-2 rounded-lg bg-emerald-600 text-white text-xs font-semibold cursor-pointer flex flex-col items-center"
                                                                } else {
                                                                    "px-2.5 py-2 rounded-lg bg-secondary text-secondary-foreground hover:bg-secondary/80 text-xs font-medium cursor-pointer disabled:opacity-40 disabled:cursor-not-allowed flex flex-col items-center"
                                                                },
                                                                onclick: move |_| {
                                                                    bch_amount_sats.set(est_sats);
                                                                    bch_custom_input.set(String::new());
                                                                    bch_custom_error.set(None);
                                                                    #[cfg(feature = "bch")]
                                                                    bch_error.set(None);
                                                                },
                                                                span { "{fiat_lbl}" }
                                                                span { class: "text-[10px] opacity-80 font-mono tabular-nums",
                                                                    "{format_bch_auto(est_sats)}"
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        } else {
                                            div { class: "grid grid-cols-3 gap-2",
                                                for (sats, lbl) in SAT_PRESETS {
                                                    {
                                                        let over_bal = bch_wallet_ready && sats.saturating_add(250) > bch_spendable;
                                                        let selected = cur_sats == sats;
                                                        rsx! {
                                                            button {
                                                                key: "bch-sat-{sats}",
                                                                r#type: "button",
                                                                disabled: over_bal,
                                                                class: if selected {
                                                                    "px-3 py-2 rounded-lg bg-emerald-600 text-white text-xs font-semibold cursor-pointer"
                                                                } else {
                                                                    "px-3 py-2 rounded-lg bg-secondary text-secondary-foreground hover:bg-secondary/80 text-xs font-medium cursor-pointer disabled:opacity-40"
                                                                },
                                                                onclick: move |_| {
                                                                    bch_amount_sats.set(sats);
                                                                    bch_custom_input.set(String::new());
                                                                    bch_custom_error.set(None);
                                                                    #[cfg(feature = "bch")]
                                                                    bch_error.set(None);
                                                                },
                                                                "{lbl}"
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }

                                        div { class: "flex items-center gap-2 mt-2",
                                            input {
                                                class: "flex-1 px-3 py-2 bg-background border border-border rounded text-sm font-mono",
                                                r#type: "text",
                                                inputmode: "decimal",
                                                placeholder: if *bch_in_bch.read() { "Custom BCH (e.g. 0.001)" } else { "Custom sats (min 546)" },
                                                value: "{bch_custom_input}",
                                                oninput: move |e| {
                                                    let val = e.value();
                                                    bch_custom_input.set(val.clone());
                                                    let trimmed = val.trim();
                                                    if trimmed.is_empty() {
                                                        bch_amount_sats.set(0);
                                                        bch_custom_error.set(None);
                                                        #[cfg(feature = "bch")]
                                                        bch_error.set(None);
                                                        return;
                                                    }
                                                    let in_bch = *bch_in_bch.peek();
                                                    let parsed = if in_bch {
                                                        parse_bch_to_sats(trimmed)
                                                    } else {
                                                        trimmed
                                                            .replace(',', "")
                                                            .parse::<u64>()
                                                            .map_err(|_| "Enter a whole number of sats (min 546).".to_string())
                                                    };
                                                    match parsed {
                                                        Ok(s) if s > 0 => {
                                                            bch_amount_sats.set(s);
                                                            bch_custom_error.set(None);
                                                            #[cfg(feature = "bch")]
                                                            bch_error.set(None);
                                                        }
                                                        Ok(_) => {
                                                            bch_amount_sats.set(0);
                                                            bch_custom_error.set(Some("Enter an amount greater than 0.".to_string()));
                                                        }
                                                        Err(err) => {
                                                            bch_amount_sats.set(0);
                                                            bch_custom_error.set(Some(err));
                                                        }
                                                    }
                                                },
                                            }
                                            div { class: "text-right shrink-0",
                                                p { class: "text-xs font-mono text-foreground", "{format_bch_sats_exact(cur_sats)}" }
                                                if let Some(ref f) = cur_fiat_str {
                                                    p { class: "text-[10px] text-emerald-600 dark:text-emerald-400 tabular-nums", "≈ {f}" }
                                                }
                                            }
                                        }
                                        if let Some(ref err) = *bch_custom_error.read() {
                                            p { class: "text-[11px] text-destructive", "{err}" }
                                        } else if cur_sats < BCH_DUST_FLOOR_SATS {
                                            p { class: "text-[11px] text-destructive",
                                                "Minimum Bitcoin Cash tip is {BCH_DUST_FLOOR_SATS} sats (dust floor)."
                                            }
                                        }
                                    }

                                    // Built-in 1-click BCH tipping section (`#[cfg(feature = "bch")]`)
                                    {
                                        #[cfg(feature = "bch")]
                                        {
                                            let rpk_bch = recipient_pubkey_for_bch.clone();
                                            let addr_for_send = resolved_bch_addr.clone();
                                            let eid_bch = event_id_for_bch.clone();
                                            let coord_bch = target_coordinate_for_bch.clone();
                                            let kind_bch = target_kind_for_bch;
                                            let toast_bch = toast;
                                            #[cfg(feature = "bch")]
                                            let live_bch_est = bch_fee_estimate.read().clone();
                                            #[cfg(feature = "bch")]
                                            let live_bch_insufficient = *bch_fee_insufficient.read();
                                            let min_fee_est = {
                                                #[cfg(feature = "bch")]
                                                {
                                                    live_bch_est
                                                        .as_ref()
                                                        .map(|e| e.fee_sats)
                                                        .unwrap_or(260)
                                                }
                                                #[cfg(not(feature = "bch"))]
                                                {
                                                    260u64
                                                }
                                            };
                                            let can_send_builtin = resolved_bch_addr.is_some()
                                                && !is_self_tip
                                                && bch_custom_error.read().is_none()
                                                && cur_sats >= BCH_DUST_FLOOR_SATS
                                                && bch_terms_ok
                                                && (!bch_wallet_ready
                                                    || (!live_bch_insufficient
                                                        && cur_sats.saturating_add(min_fee_est) <= bch_spendable))
                                                && !*bch_sending.read();
                                            rsx! {
                                                if !bch_terms_ok {
                                                    div { class: "rounded-xl border border-amber-500/35 bg-amber-500/10 p-3 space-y-1.5 text-xs",
                                                        p { class: "font-semibold text-foreground",
                                                            "Want 1-click BCH tipping?"
                                                        }
                                                        p { class: "text-muted-foreground",
                                                            "Activate your self-custodial Bitcoin Cash wallet in /wallet, or scan the BIP-21 QR below with any external BCH wallet."
                                                        }
                                                        Link {
                                                            to: crate::routes::Route::WalletHub {
                                                                asset: Some("bch".to_string()),
                                                                wallet: None,
                                                                tab: None,
                                                                uri: None,
                                                            },
                                                            class: "inline-flex items-center px-3 py-1.5 rounded-lg bg-emerald-600 hover:bg-emerald-700 text-white font-semibold transition",
                                                            "Open BCH Wallet →"
                                                        }
                                                    }
                                                } else {
                                                    div { class: "space-y-2",
                                                        input {
                                                            class: "w-full px-3 py-2 bg-background border border-border rounded text-sm",
                                                            r#type: "text",
                                                            placeholder: "Optional public tip message…",
                                                            value: "{zap_message}",
                                                            oninput: move |e| zap_message.set(e.value()),
                                                        }
                                                        label { class: "flex items-center gap-2 text-xs text-muted-foreground cursor-pointer",
                                                            input {
                                                                r#type: "checkbox",
                                                                checked: *bch_anonymous.read(),
                                                                onchange: move |e| bch_anonymous.set(e.checked()),
                                                            }
                                                            span { "Send anonymously (sign Nostr tip receipt with an ephemeral key)" }
                                                        }
                                                    }

                                                    if let Some(ref est) = live_bch_est {
                                                        p { class: "text-[11px] text-muted-foreground flex items-center justify-between px-0.5",
                                                            span { "Network fee ({est.input_count} input(s) · ~{est.estimated_bytes} B)" }
                                                            span { class: "font-mono text-foreground tabular-nums",
                                                                "{est.fee_sats} sats · 0% platform fee"
                                                            }
                                                        }
                                                    } else if bch_wallet_ready && live_bch_insufficient {
                                                        p { class: "text-[11px] text-destructive",
                                                            "Insufficient spendable BCH balance to cover amount + multi-input miner fee."
                                                        }
                                                    }

                                                    if let Some(ref err) = *bch_error.read() {
                                                        p { class: "text-xs text-destructive break-words", "{err}" }
                                                    }

                                                    button {
                                                        r#type: "button",
                                                        disabled: !can_send_builtin,
                                                        class: "w-full py-2.5 rounded-xl bg-emerald-600 hover:bg-emerald-700 text-white text-sm font-semibold disabled:opacity-50 transition cursor-pointer",
                                                        onclick: move |_| {
                                                            let Some(raddr) = addr_for_send.clone() else {
                                                                bch_error.set(Some("Recipient has no Bitcoin Cash address".to_string()));
                                                                return;
                                                            };
                                                            let rpk = rpk_bch.clone();
                                                            let eid = eid_bch.clone();
                                                            let coord = coord_bch.clone();
                                                            let k_opt = kind_bch;
                                                            let comment = zap_message.peek().clone();
                                                            let anon = *bch_anonymous.peek();
                                                            let sats = *bch_amount_sats.peek();
                                                            bch_sending.set(true);
                                                            bch_error.set(None);
                                                            spawn(async move {
                                                                if !bch::is_wallet_ready()
                                                                    && let Err(e) = bch::init_wallet().await
                                                                {
                                                                    bch_error.set(Some(e));
                                                                    bch_sending.set(false);
                                                                    return;
                                                                }
                                                                match bch::send_bch_tip(bch::SendBchTipRequest {
                                                                    recipient_pubkey: rpk,
                                                                    recipient_address: raddr,
                                                                    amount_sats: sats,
                                                                    comment,
                                                                    target_event_id: eid,
                                                                    target_relay_hint: None,
                                                                    target_coordinate: coord,
                                                                    target_kind: k_opt,
                                                                    anonymous: anon,
                                                                    is_superchat: false,
                                                                })
                                                                .await
                                                                {
                                                                    Ok(outcome) => {
                                                                        log::info!(
                                                                            "BCH tip sent: tx={}:{} receipt={:?}",
                                                                            outcome.txid,
                                                                            outcome.vout,
                                                                            outcome.receipt_event_id
                                                                        );
                                                                        toast_bch.success(
                                                                            "BCH Tip Sent!".to_string(),
                                                                            ToastOptions::new()
                                                                                .description(format!(
                                                                                    "Sent {} (fee {} sats · 0% platform fee)",
                                                                                    format_bch_auto(outcome.amount_sats),
                                                                                    outcome.fee_sats
                                                                                ))
                                                                                .duration(Duration::from_secs(3))
                                                                                .permanent(false),
                                                                        );
                                                                        bch_sending.set(false);
                                                                        notify_success();
                                                                    }
                                                                    Err(e) => {
                                                                        bch_error.set(Some(e));
                                                                        bch_sending.set(false);
                                                                    }
                                                                }
                                                            });
                                                        },
                                                        if *bch_sending.read() {
                                                            "Signing & Broadcasting BCH…"
                                                        } else {
                                                            "Send {format_bch_auto(cur_sats)} BCH Tip (0% Fee)"
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                        #[cfg(not(feature = "bch"))]
                                        {
                                            rsx! {}
                                        }
                                    }

                                    // Dynamic BIP-21 QR for external BCH wallets, guests, and playstore
                                    if let (Some(addr), Some(uri)) = (resolved_bch_addr.as_ref(), dynamic_bip21_uri.as_ref()) {
                                        div { class: "pt-3 border-t border-border/60 flex flex-col items-center gap-3",
                                            p { class: "text-[11px] font-medium text-muted-foreground",
                                                "Or scan with any external Bitcoin Cash wallet"
                                            }
                                            div { class: "p-2.5 bg-white rounded-xl border border-border",
                                                crate::components::qr_code::QrCodeSvg {
                                                    value: uri.clone(),
                                                    label: Some(format!("Bitcoin Cash payment QR for {addr}")),
                                                    class: Some("w-40 h-40".to_string()),
                                                }
                                            }
                                            div { class: "flex flex-wrap items-center justify-center gap-2",
                                                crate::components::copy_button::CopyButton {
                                                    value: addr.clone(),
                                                    label: Some("Copy CashAddr".to_string()),
                                                    icon: true,
                                                }
                                                if uri != addr {
                                                    crate::components::copy_button::CopyButton {
                                                        value: uri.clone(),
                                                        label: Some("Copy BIP-21 URI".to_string()),
                                                        icon: true,
                                                    }
                                                }
                                                {
                                                    #[cfg(feature = "external_payment_uris")]
                                                    {
                                                        rsx! {
                                                            a {
                                                                href: "{uri}",
                                                                class: "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium text-foreground",
                                                                "Open Wallet"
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
                                    }
                                }
                            }
                        } else if scruple_tab_open {
                            #[cfg(feature = "scruple")]
                            {
                                use crate::stores::scruple::ScrupleWalletStoreStoreExt;
                                use nostrblue_protocol::scruple_tips::{
                                    format_grains_exact, format_scruple_auto,
                                    parse_kind0_scruple_fields, SCRUPLE_L1_DUST_GRAINS,
                                };
                                use nostrblue_protocol::scruple_types::MAX_MEMO_LEN as SCRUPLE_MAX_MEMO_LEN;
                                const SCRUPLE_PRESETS: [(u64, &str); 6] = [
                                    (10_000, "10k gr"),
                                    (50_000, "50k gr"),
                                    (10_000_000, "0.1 XSL"),
                                    (50_000_000, "0.5 XSL"),
                                    (100_000_000, "1 XSL"),
                                    (500_000_000, "5 XSL"),
                                ];
                                let cfg_snap = scruple_tip_config.read().clone();
                                let kind0_scruple =
                                    crate::stores::profiles::get_cached_profile(
                                        &recipient_pubkey_for_scruple,
                                    )
                                    .and_then(|p| p.raw_metadata_json)
                                    .map(|raw| parse_kind0_scruple_fields(&raw));
                                let l1_target_opt = payto_targets
                                    .read()
                                    .iter()
                                    .find(|t| t.payto_type == "scruple")
                                    .cloned();
                                let recip_pk_scruple = recipient_pubkey_for_scruple.clone();
                                let event_id_scruple = event_id_for_scruple.clone();
                                let coord_scruple = target_coordinate_for_scruple.clone();
                                let kind_scruple = target_kind_for_scruple;
                                let toast_scruple = toast;
                                let terms_accepted = scruple::check_terms_accepted();
                                let wallet_ready = scruple::is_wallet_ready();
                                let scruple_store = scruple::SCRUPLE_WALLET.resolve();
                                let ecash_bal = *scruple_store.ecash_balance_grains().read();
                                let l1_bal = *scruple_store.onchain_spendable_grains().read();
                                let joined_feds = scruple_store.federations().read().clone();
                                let matched_swap_fee = cfg_snap.as_ref().and_then(|cfg| {
                                    joined_feds
                                        .iter()
                                        .filter(|f| cfg.accepts_federation(&f.federation_id))
                                        .max_by_key(|f| f.unspent_grains)
                                        .map(|f| f.swap_fee_grains)
                                });
                                let l1_addr_for_send = l1_target_opt
                                    .as_ref()
                                    .map(|t| t.address.clone())
                                    .or_else(|| {
                                        kind0_scruple.as_ref().and_then(|k| k.l1_address.clone())
                                    });
                                let min_l1_label = format_grains_exact(SCRUPLE_L1_DUST_GRAINS);
                                let has_both_rails = cfg_snap.is_some() && l1_addr_for_send.is_some();
                                let use_ecash_rail = match *scruple_rail_choice.read() {
                                    Some(true) if cfg_snap.is_some() => true,
                                    Some(false) if l1_addr_for_send.is_some() => false,
                                    _ => cfg_snap.is_some(),
                                };
                                let first_recipient_mint = cfg_snap
                                    .as_ref()
                                    .and_then(|c| c.mints.first().cloned());

                                rsx! {
                                    div { class: "space-y-4",
                                        if !terms_accepted {
                                            div { class: "rounded-xl border border-amber-500/35 bg-amber-500/10 p-3.5 space-y-2 text-xs",
                                                p { class: "font-semibold text-foreground",
                                                    "Set up your Scruple Wallet first"
                                                }
                                                p { class: "text-muted-foreground",
                                                    "Accept the Scruple wallet terms and initialize your 24-word Funding Key before sending Scruple tips."
                                                }
                                                Link {
                                                    to: crate::routes::Route::WalletHub {
                                                        asset: Some("xsl".to_string()),
                                                        wallet: None,
                                                        tab: None,
                                                        uri: None,
                                                    },
                                                    class: "inline-flex items-center px-3 py-1.5 rounded-lg bg-teal-600 hover:bg-teal-700 text-white font-semibold transition",
                                                    "Open Scruple Wallet →"
                                                }
                                            }
                                        }
                                        if has_both_rails {
                                            div { class: "grid grid-cols-2 gap-1.5 p-1 rounded-xl bg-muted border border-border text-xs",
                                                button {
                                                    r#type: "button",
                                                    class: if use_ecash_rail {
                                                        "py-1.5 px-2.5 rounded-lg bg-background text-foreground font-semibold shadow-xs cursor-pointer"
                                                    } else {
                                                        "py-1.5 px-2.5 rounded-lg text-muted-foreground hover:text-foreground font-medium cursor-pointer"
                                                    },
                                                    onclick: move |_| {
                                                        scruple_rail_choice.set(Some(true));
                                                        scruple_error.set(None);
                                                    },
                                                    "Instant eCash Tip"
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: if !use_ecash_rail {
                                                        "py-1.5 px-2.5 rounded-lg bg-background text-foreground font-semibold shadow-xs cursor-pointer"
                                                    } else {
                                                        "py-1.5 px-2.5 rounded-lg text-muted-foreground hover:text-foreground font-medium cursor-pointer"
                                                    },
                                                    onclick: move |_| {
                                                        scruple_rail_choice.set(Some(false));
                                                        scruple_error.set(None);
                                                    },
                                                    "On-Chain L1"
                                                }
                                            }
                                        }
                                        if use_ecash_rail && let Some(ref cfg) = cfg_snap {
                                            div { class: "rounded-lg border border-teal-500/30 bg-teal-500/10 p-3 text-xs text-teal-800 dark:text-teal-200 flex flex-wrap items-center justify-between gap-2",
                                                span {
                                                    "✓ Recipient accepts instant private Scruple Tips (kind:9322) across {cfg.mints.len()} mint(s)."
                                                }
                                                if wallet_ready {
                                                    span { class: "font-mono font-semibold tabular-nums",
                                                        "Spending: {format_scruple_auto(ecash_bal)}"
                                                    }
                                                }
                                            }
                                            if wallet_ready && matched_swap_fee.is_none() {
                                                div { class: "rounded-lg border border-amber-500/40 bg-amber-500/10 p-3 space-y-2 text-xs",
                                                    p { class: "text-amber-800 dark:text-amber-200 font-medium",
                                                        "No shared Scruple mint joined with this recipient yet."
                                                    }
                                                    if let Some(ref mint) = first_recipient_mint {
                                                        {
                                                            let gw = mint.gateway_url.clone();
                                                            let gw_label = gw.clone();
                                                            let expected_fid = mint.fed_id.clone();
                                                            rsx! {
                                                                div { class: "flex flex-wrap items-center justify-between gap-2",
                                                                    span { class: "font-mono text-[11px] text-muted-foreground break-all", "{gw_label}" }
                                                                    button {
                                                                        r#type: "button",
                                                                        disabled: *scruple_joining_mint.read(),
                                                                        class: "px-2.5 py-1 rounded-lg bg-amber-600 hover:bg-amber-700 text-white text-[11px] font-semibold disabled:opacity-50 cursor-pointer shrink-0",
                                                                        onclick: move |_| {
                                                                            let url = gw.clone();
                                                                            let fid = expected_fid.clone();
                                                                            scruple_joining_mint.set(true);
                                                                            scruple_error.set(None);
                                                                            spawn(async move {
                                                                                if let Err(e) = scruple::join_federation_pinned(&[url], None, Some(&fid)).await {
                                                                                    scruple_error.set(Some(e));
                                                                                }
                                                                                scruple_joining_mint.set(false);
                                                                            });
                                                                        },
                                                                        if *scruple_joining_mint.read() {
                                                                            "Joining Mint…"
                                                                        } else {
                                                                            "Verify & Join Recipient's Mint"
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        } else if l1_addr_for_send.is_some() {
                                            div { class: "rounded-lg border border-border bg-muted/40 p-3 text-xs text-muted-foreground flex flex-wrap items-center justify-between gap-2",
                                                span {
                                                    "Recipient has a Scruple On-Chain L1 address (min {min_l1_label})."
                                                }
                                                if wallet_ready {
                                                    span { class: "font-mono font-semibold text-foreground tabular-nums",
                                                        "Saving: {format_scruple_auto(l1_bal)}"
                                                    }
                                                }
                                            }
                                        }

                                        div { class: "space-y-2",
                                            div { class: "flex items-center justify-between",
                                                label { class: "block text-sm font-medium", "Select Amount (Scruple)" }
                                                button {
                                                    r#type: "button",
                                                    class: "text-xs text-primary hover:underline cursor-pointer",
                                                    onclick: move |_| {
                                                        let prev = *scruple_in_xsl.peek();
                                                        let next = !prev;
                                                        let cur_text = scruple_custom_input.peek().clone();
                                                        if !cur_text.trim().is_empty() {
                                                            if let Ok(g) = crate::components::scruple::parse_scruple_input_to_grains(&cur_text, prev)
                                                                && g > 0
                                                            {
                                                                let converted = if next {
                                                                    nostrblue_protocol::scruple_tips::format_xsl_number(g)
                                                                        .replace(',', "")
                                                                } else {
                                                                    g.to_string()
                                                                };
                                                                scruple_custom_input.set(converted);
                                                                scruple_amount_grains.set(g);
                                                                scruple_error.set(None);
                                                            } else {
                                                                match crate::components::scruple::parse_scruple_input_to_grains(&cur_text, next) {
                                                                    Ok(g) if g > 0 => {
                                                                        scruple_amount_grains.set(g);
                                                                        scruple_error.set(None);
                                                                    }
                                                                    Ok(_) => {
                                                                        scruple_amount_grains.set(0);
                                                                        scruple_error.set(Some("Enter an amount greater than 0.".to_string()));
                                                                    }
                                                                    Err(err) => {
                                                                        scruple_amount_grains.set(0);
                                                                        scruple_error.set(Some(err));
                                                                    }
                                                                }
                                                            }
                                                        }
                                                        scruple_in_xsl.set(next);
                                                    },
                                                    if *scruple_in_xsl.read() { "Input: XSL" } else { "Input: grains" }
                                                }
                                            }
                                            div { class: "grid grid-cols-3 gap-2",
                                                for (amt, label) in SCRUPLE_PRESETS {
                                                    button {
                                                        key: "{amt}",
                                                        r#type: "button",
                                                        class: if *scruple_amount_grains.read() == amt {
                                                            "px-3 py-2 rounded-lg bg-teal-600 text-white text-xs font-semibold cursor-pointer"
                                                        } else {
                                                            "px-3 py-2 rounded-lg bg-secondary text-secondary-foreground hover:bg-secondary/80 text-xs font-medium cursor-pointer"
                                                        },
                                                        onclick: move |_| {
                                                            scruple_amount_grains.set(amt);
                                                            scruple_custom_input.set(String::new());
                                                            scruple_error.set(None);
                                                        },
                                                        "{label}"
                                                    }
                                                }
                                            }
                                            div { class: "flex items-center gap-2 mt-2",
                                                input {
                                                    class: "flex-1 px-3 py-2 bg-background border border-border rounded text-sm font-mono",
                                                    r#type: "text",
                                                    placeholder: if *scruple_in_xsl.read() { "Custom XSL (e.g. 0.25)" } else { "Custom grains (e.g. 25000)" },
                                                    value: "{scruple_custom_input}",
                                                    oninput: move |e| {
                                                        let val = e.value();
                                                        scruple_custom_input.set(val.clone());
                                                        if val.trim().is_empty() {
                                                            scruple_amount_grains.set(0);
                                                            scruple_error.set(None);
                                                        } else {
                                                            match crate::components::scruple::parse_scruple_input_to_grains(&val, *scruple_in_xsl.peek()) {
                                                                Ok(g) if g > 0 => {
                                                                    scruple_amount_grains.set(g);
                                                                    scruple_error.set(None);
                                                                }
                                                                Ok(_) => {
                                                                    scruple_amount_grains.set(0);
                                                                    scruple_error.set(Some("Enter an amount greater than 0.".to_string()));
                                                                }
                                                                Err(err) => {
                                                                    scruple_amount_grains.set(0);
                                                                    scruple_error.set(Some(err));
                                                                }
                                                            }
                                                        }
                                                    },
                                                }
                                                span { class: "text-xs font-mono text-muted-foreground shrink-0",
                                                    "{format_grains_exact(*scruple_amount_grains.read())}"
                                                }
                                            }
                                        }

                                        if use_ecash_rail {
                                            {
                                                let note_bytes = zap_message.read().len();
                                                let exceeds_token_memo = note_bytes > SCRUPLE_MAX_MEMO_LEN;
                                                rsx! {
                                                    div { class: "space-y-2",
                                                        div { class: "space-y-1",
                                                            input {
                                                                class: "w-full px-3 py-2 bg-background border border-border rounded text-sm",
                                                                r#type: "text",
                                                                placeholder: "Optional tip note…",
                                                                value: "{zap_message}",
                                                                oninput: move |e| zap_message.set(e.value()),
                                                            }
                                                            if note_bytes > 0 {
                                                                div { class: "flex items-center justify-between gap-2 text-[11px] text-muted-foreground",
                                                                    if exceeds_token_memo {
                                                                        span { class: "text-amber-600 dark:text-amber-400",
                                                                            "Full note is published on Nostr; embedded eCash token memo trims to {SCRUPLE_MAX_MEMO_LEN} UTF-8 bytes."
                                                                        }
                                                                    } else {
                                                                        span { "Included in Nostr tip note & eCash token memo" }
                                                                    }
                                                                    span { class: "font-mono tabular-nums shrink-0",
                                                                        "{note_bytes}/{SCRUPLE_MAX_MEMO_LEN} B"
                                                                    }
                                                                }
                                                            }
                                                        }
                                                        label { class: "flex items-center gap-2 text-xs text-muted-foreground cursor-pointer",
                                                            input {
                                                                r#type: "checkbox",
                                                                checked: *scruple_anonymous.read(),
                                                                onchange: move |e| scruple_anonymous.set(e.checked()),
                                                            }
                                                            span { "Send anonymously (sign kind:9322 with a fresh ephemeral key)" }
                                                        }
                                                    }
                                                }
                                            }
                                        }

                                        if let Some(ref err) = *scruple_error.read() {
                                            p { class: "text-xs text-destructive break-words", "{err}" }
                                        }

                                        button {
                                            r#type: "button",
                                            disabled: *scruple_sending.read() || !terms_accepted || *scruple_amount_grains.read() == 0,
                                            class: "w-full py-2.5 rounded-xl bg-teal-600 hover:bg-teal-700 text-white text-sm font-semibold disabled:opacity-50 transition cursor-pointer",
                                            onclick: move |_| {
                                                let amt = *scruple_amount_grains.peek();
                                                let comment = zap_message.peek().clone();
                                                let anon = *scruple_anonymous.peek();
                                                let send_via_ecash = use_ecash_rail;
                                                if send_via_ecash && let Some(fee) = matched_swap_fee && amt <= fee {
                                                    scruple_error.set(Some(format!(
                                                        "Tip amount ({}) must exceed the federation swap fee ({}).",
                                                        format_grains_exact(amt),
                                                        format_grains_exact(fee)
                                                    )));
                                                    return;
                                                }
                                                if !send_via_ecash && amt < SCRUPLE_L1_DUST_GRAINS {
                                                    scruple_error.set(Some(format!(
                                                        "On-chain Scruple sends require at least {min_l1_label}."
                                                    )));
                                                    return;
                                                }
                                                let rpk = recip_pk_scruple.clone();
                                                let eid = event_id_scruple.clone();
                                                let coord = coord_scruple.clone();
                                                let k_opt = kind_scruple;
                                                let l1_addr = l1_addr_for_send.clone();
                                                scruple_sending.set(true);
                                                scruple_error.set(None);
                                                spawn(async move {
                                                    if !scruple::check_terms_accepted() {
                                                        scruple_error.set(Some("Accept Scruple Wallet terms in /wallet first.".to_string()));
                                                        scruple_sending.set(false);
                                                        return;
                                                    }
                                                    if !scruple::is_wallet_ready()
                                                        && let Err(e) = scruple::init_wallet().await
                                                    {
                                                        scruple_error.set(Some(e));
                                                        scruple_sending.set(false);
                                                        return;
                                                    }
                                                    let outcome = if send_via_ecash {
                                                        scruple::send_scruple_tip(scruple::SendScrupleTipRequest {
                                                            recipient_pubkey: rpk,
                                                            amount_grains: amt,
                                                            comment,
                                                            target_event_id: eid,
                                                            target_coordinate: coord,
                                                            target_kind: k_opt,
                                                            anonymous: anon,
                                                            federation_id: None,
                                                        })
                                                        .await
                                                        .map(|r| format!("Sent {} Scruple tip!", format_scruple_auto(r.amount_grains)))
                                                    } else if let Some(addr) = l1_addr {
                                                        scruple::send_l1_with_options(&addr, amt, None, true)
                                                            .await
                                                            .map(|r| format!("Broadcast {} on Scruple L1!", format_scruple_auto(r.amount_grains)))
                                                    } else {
                                                        Err("Recipient has no Scruple tip config or L1 address".to_string())
                                                    };
                                                    match outcome {
                                                        Ok(desc) => {
                                                            toast_scruple.success(
                                                                "Scruple sent!".to_string(),
                                                                ToastOptions::new()
                                                                    .description(desc)
                                                                    .duration(Duration::from_secs(3))
                                                                    .permanent(false),
                                                            );
                                                            scruple_sending.set(false);
                                                            notify_success();
                                                        }
                                                        Err(e) => {
                                                            scruple_error.set(Some(e));
                                                            scruple_sending.set(false);
                                                        }
                                                    }
                                                });
                                            },
                                            if *scruple_sending.read() {
                                                if use_ecash_rail {
                                                    "Proving STARK & Sending Scruple…"
                                                } else {
                                                    "Signing & Broadcasting L1…"
                                                }
                                            } else if use_ecash_rail {
                                                "Send {format_scruple_auto(*scruple_amount_grains.read())} Tip"
                                            } else {
                                                "Send {format_scruple_auto(*scruple_amount_grains.read())} On-Chain"
                                            }
                                        }

                                        if let Some(ref target) = l1_target_opt {
                                            div { class: "pt-3 border-t border-border/60",
                                                crate::components::PayToTargetPanel { target: target.clone() }
                                            }
                                        }
                                    }
                                }
                            }
                            #[cfg(not(feature = "scruple"))]
                            {
                                rsx! {}
                            }
                        } else if let Some(target) = selected_payto.read().clone() {
                            rsx! { crate::components::PayToTargetPanel { target: target.clone() } }
                        } else {
                            rsx! {
                    {
                        #[cfg(feature = "cashu")]
                        {
                            rsx! {
                                if !props.lightning_only && settings_store::SETTINGS.read().payment_method_preference == "cashu_first" {
                                    if *checking_nutzap.read() {
                                        div { class: "bg-blue-50 dark:bg-blue-900/20 border border-blue-200 dark:border-blue-800 rounded-lg p-3 mb-4",
                                            p { class: "text-sm text-blue-700 dark:text-blue-300",
                                                "Checking nutzap availability..."
                                            }
                                        }
                                    } else if let Some(mint) = nutzap_mint.read().as_ref() {
                                        {
                                            let normalized_url = cashu::normalize_mint_url(&mint.url);
                                            if mint.unit != "sat" {
                                                rsx! {
                                                    div { class: "bg-amber-50 dark:bg-amber-900/20 border border-amber-200 dark:border-amber-800 rounded-lg p-3 mb-4",
                                                        p { class: "text-sm text-amber-700 dark:text-amber-300",
                                                            "Mint uses '{mint.unit}' unit, not sats. Will use Lightning."
                                                        }
                                                    }
                                                }
                                            } else {
                                                let balance = cashu::get_mint_unit_spendable_balance(
                                                    &normalized_url,
                                                    &mint.unit,
                                                );
                                                rsx! {
                                                    div { class: "bg-green-50 dark:bg-green-900/20 border border-green-200 dark:border-green-800 rounded-lg p-3 mb-4",
                                                        p { class: "text-sm text-green-700 dark:text-green-300",
                                                            "✓ Nutzap available via {normalized_url} ({balance} sats at mint)"
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    } else {
                                        div { class: "bg-amber-50 dark:bg-amber-900/20 border border-amber-200 dark:border-amber-800 rounded-lg p-3 mb-4",
                                            p { class: "text-sm text-amber-700 dark:text-amber-300",
                                                "Recipient doesn't support nutzaps. Will use Lightning."
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    div { class: "space-y-2",
                        div { class: "flex items-center justify-between mb-2",
                            label { class: "block text-sm font-medium", "Select Amount (sats)" }
                            if props.min_amount.is_some() || props.max_amount.is_some() {
                                span { class: "text-xs text-muted-foreground",
                                    {
                                        match (props.min_amount, props.max_amount) {
                                            (Some(min), Some(max)) if min == max => format!("Exact: {min} sats"),
                                            (Some(min), Some(max)) => format!("Allowed: {min}–{max} sats"),
                                            (Some(min), None) => format!("Min: {min} sats"),
                                            (None, Some(max)) => format!("Max: {max} sats"),
                                            (None, None) => String::new(),
                                        }
                                    }
                                }
                            }
                        }
                        div { class: "grid grid-cols-3 gap-2",
                            for amount in crate::services::payments::quick_zap::current_zap_presets_tracked() {
                                {
                                    let out_of_range = validate_zap_amount(amount, props.min_amount, props.max_amount).is_err();
                                    rsx! {
                                        button {
                                            key: "preset-{amount}",
                                            r#type: "button",
                                            disabled: out_of_range,
                                            class: if out_of_range {
                                                "px-4 py-2 rounded bg-muted text-muted-foreground/50 cursor-not-allowed"
                                            } else if *zap_amount.read() == amount {
                                                "px-4 py-2 rounded bg-primary text-primary-foreground font-medium"
                                            } else {
                                                "px-4 py-2 rounded bg-secondary text-secondary-foreground hover:bg-secondary/80"
                                            },
                                            onclick: move |_| {
                                                if !out_of_range {
                                                    custom_amount.set(String::new());
                                                    zap_amount.set(amount);
                                                    error_msg.set(None);
                                                }
                                            },
                                            "{amount}"
                                        }
                                    }
                                }
                            }
                        }
                        div { class: "flex items-center gap-2 mt-2",
                            input {
                                class: "flex-1 px-3 py-2 bg-background border border-border rounded",
                                r#type: "number",
                                min: props.min_amount.unwrap_or(1).max(1).to_string(),
                                max: props.max_amount.map(|m| m.to_string()).unwrap_or_default(),
                                placeholder: "Custom amount",
                                value: "{custom_amount}",
                                oninput: move |e| {
                                    custom_amount.set(e.value());
                                    if let Ok(amt) = e.value().parse::<u64>() {
                                        zap_amount.set(amt);
                                        error_msg.set(validate_zap_amount(amt, props.min_amount, props.max_amount).err());
                                    }
                                },
                            }
                            span { class: "text-sm text-muted-foreground", "sats" }
                        }
                    }
                    ZapVisibilitySelector {
                        visibility: zap_visibility,
                        recipient: props.recipient_name.clone(),
                    }
                    // Multi-rail inline Bitcoin provider switcher (strictly filtered to BtcSats)
                    {
                        use nostrblue_protocol::wallet_keys::{
                            find_rail_spec, rail_ids, PaymentAssetKind,
                        };
                        let settings_snap = settings_store::SETTINGS.read().clone();
                        let active_rails: Vec<String> = settings_snap
                            .payments
                            .effective_ordered_rails_for_asset(
                                PaymentAssetKind::BtcSats,
                                &settings_snap,
                            )
                            .into_iter()
                            .filter(|r| r != rail_ids::WEBLN || webln_available)
                            .collect();
                        if !active_rails.is_empty() {
                            rsx! {
                                div { class: "space-y-1.5",
                                    div { class: "flex items-center justify-between gap-2",
                                        span { class: "text-xs font-medium text-muted-foreground", "Bitcoin provider" }
                                        Link {
                                            to: crate::routes::Route::SettingsPayments {},
                                            onclick: move |_| props.on_close.call(()),
                                            class: "text-xs text-primary hover:underline",
                                            "Manage providers"
                                        }
                                    }
                                    div { class: "flex flex-wrap gap-1.5",
                                        button {
                                            r#type: "button",
                                            class: if selected_wallet_override.read().is_none() {
                                                "px-2.5 py-1 rounded-full text-xs font-medium bg-primary text-primary-foreground"
                                            } else {
                                                "px-2.5 py-1 rounded-full text-xs font-medium border border-border text-muted-foreground hover:text-foreground hover:bg-accent"
                                            },
                                            onclick: move |_| selected_wallet_override.set(None),
                                            "Auto"
                                        }
                                        for rail_id in active_rails.iter() {
                                            {
                                                let rid = rail_id.clone();
                                                let selected = selected_wallet_override
                                                    .read()
                                                    .as_deref()
                                                    == Some(rail_id.as_str());
                                                let label = find_rail_spec(rail_id)
                                                    .map(|s| s.short_label)
                                                    .unwrap_or(rail_id.as_str());
                                                rsx! {
                                                    button {
                                                        key: "zap-rail-{rail_id}",
                                                        r#type: "button",
                                                        class: if selected {
                                                            "px-2.5 py-1 rounded-full text-xs font-medium bg-primary text-primary-foreground"
                                                        } else {
                                                            "px-2.5 py-1 rounded-full text-xs font-medium border border-border text-muted-foreground hover:text-foreground hover:bg-accent"
                                                        },
                                                        onclick: move |_| selected_wallet_override.set(Some(rid.clone())),
                                                        "{label}"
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
                    div { class: "space-y-2",
                        label { class: "block text-sm font-medium",
                            match *zap_visibility.read() {
                                ZapVisibility::Private => "Private message (optional)",
                                ZapVisibility::NonZap => "Comment (optional)",
                                ZapVisibility::Public | ZapVisibility::Anonymous => "Message (optional)",
                            }
                        }
                        textarea {
                            class: "w-full px-3 py-2 bg-background border border-border rounded resize-none",
                            rows: 3,
                            placeholder: match *zap_visibility.read() {
                                ZapVisibility::Private => "Encrypted message only the recipient can read...",
                                ZapVisibility::NonZap => "Optional LNURL comment (no Nostr receipt created)...",
                                ZapVisibility::Public | ZapVisibility::Anonymous => "Add a message with your zap...",
                            },
                            value: "{zap_message}",
                            oninput: move |e| zap_message.set(e.value()),
                        }
                    }
                    div { class: "flex gap-2 pt-2",
                        button {
                            class: "flex-1 bg-secondary text-secondary-foreground px-4 py-2 rounded hover:bg-secondary/90 transition",
                            onclick: move |_| props.on_close.call(()),
                            "Cancel"
                        }
                        button {
                            class: "flex-1 bg-yellow-500 text-white px-4 py-2 rounded hover:bg-yellow-600 transition font-medium disabled:opacity-50 disabled:cursor-not-allowed",
                            disabled: *loading.read() || *lightning_ambiguous_locked.read() || validate_zap_amount(*zap_amount.read(), props.min_amount, props.max_amount).is_err(),
                            onclick: handle_zap,
                            if *lightning_ambiguous_locked.read() {
                                "Payment status uncertain — check wallet"
                            } else if *loading.read() {
                                "⚡ Creating invoice..."
                            } else if *zap_visibility.read() == ZapVisibility::NonZap {
                                "⚡ Pay {zap_amount} sats"
                            } else {
                                "⚡ Zap {zap_amount} sats"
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_zap_amount_enforces_bounds() {
        assert_eq!(clamp_zap_amount(0, None, None), 1);
        assert_eq!(clamp_zap_amount(21, Some(100), None), 100);
        assert_eq!(clamp_zap_amount(500, None, Some(100)), 100);
        assert_eq!(clamp_zap_amount(21, Some(50), Some(100)), 50);
        assert_eq!(clamp_zap_amount(75, Some(50), Some(100)), 75);
        assert_eq!(clamp_zap_amount(200, Some(50), Some(100)), 100);
    }

    #[test]
    fn validate_zap_amount_checks_min_and_max() {
        assert!(validate_zap_amount(0, None, None).is_err());
        assert!(validate_zap_amount(1, None, None).is_ok());
        assert!(validate_zap_amount(20, Some(21), Some(100)).is_err());
        assert!(validate_zap_amount(21, Some(21), Some(100)).is_ok());
        assert!(validate_zap_amount(100, Some(21), Some(100)).is_ok());
        assert!(validate_zap_amount(101, Some(21), Some(100)).is_err());
    }

    #[test]
    fn split_leg_retry_never_retries_paid_or_ambiguous_legs() {
        assert!(split_leg_eligible_for_retry(&SplitLegStatus::Pending));
        assert!(split_leg_eligible_for_retry(&SplitLegStatus::Failed {
            reason: "no route".to_string(),
        }));
        assert!(!split_leg_eligible_for_retry(&SplitLegStatus::Paid {
            via: "NWC".to_string(),
        }));
        assert!(!split_leg_eligible_for_retry(&SplitLegStatus::Ambiguous {
            reason: "timeout".to_string(),
            confirmed_manual_override: false,
        }));
        assert!(!split_leg_eligible_for_retry(&SplitLegStatus::Ambiguous {
            reason: "timeout".to_string(),
            confirmed_manual_override: true,
        }));
    }

    #[test]
    fn zap_split_banner_surfaces_single_recipient_forwarding() {
        use nostrblue_protocol::zap_splits::ZapSplit;
        let author = "aa".repeat(32);
        let beneficiary = "bb".repeat(32);
        let same_author_split = vec![ZapSplit {
            pubkey_hex: author.to_uppercase(),
            relay_hint: None,
            weight: 1,
        }];
        let forwarded_split = vec![ZapSplit {
            pubkey_hex: beneficiary.clone(),
            relay_hint: None,
            weight: 1,
        }];
        let multi_split = vec![
            ZapSplit {
                pubkey_hex: author.clone(),
                relay_hint: None,
                weight: 1,
            },
            ZapSplit {
                pubkey_hex: beneficiary,
                relay_hint: None,
                weight: 1,
            },
        ];
        assert!(!should_show_zap_split_banner(&[], &author));
        assert!(!should_show_zap_split_banner(&same_author_split, &author));
        assert!(should_show_zap_split_banner(&forwarded_split, &author));
        assert!(should_show_zap_split_banner(&multi_split, &author));
    }

    #[test]
    fn onchain_zap_outputs_enforces_546_split_dust_floor_and_derives_taproot_addresses() {
        use nostr::key::Keys;
        use nostrblue_protocol::zap_splits::{ZapSplit, ZapSplitRecipient};

        let k1 = Keys::generate();
        let k2 = Keys::generate();
        let pk1 = k1.public_key().to_hex();
        let pk2 = k2.public_key().to_hex();
        let splits = vec![
            ZapSplitRecipient::from_zap_split(&ZapSplit {
                pubkey_hex: pk1.clone(),
                relay_hint: None,
                weight: 1,
            }),
            ZapSplitRecipient::from_zap_split(&ZapSplit {
                pubkey_hex: pk2.clone(),
                relay_hint: None,
                weight: 1,
            }),
        ];

        // 1_000 sats split 50/50 = 500 sats each < 546 dust floor -> must reject!
        assert!(compute_onchain_zap_outputs(&splits, &pk1, 1_000).is_err());

        // 1_092 sats split 50/50 = 546 sats each >= 546 dust floor -> succeeds with deterministic bc1p addresses!
        let outs = compute_onchain_zap_outputs(&splits, &pk1, 1_092).expect("valid split outputs");
        assert_eq!(outs.len(), 2);
        assert_eq!(outs[0].amount_sats, 546);
        assert_eq!(outs[1].amount_sats, 546);
        assert!(outs[0].taproot_address.starts_with("bc1p"));
        assert!(outs[1].taproot_address.starts_with("bc1p"));
        assert_ne!(outs[0].taproot_address, outs[1].taproot_address);
    }

    #[test]
    fn onchain_zap_outputs_single_recipient_enforces_p2tr_330_dust_floor() {
        use nostr::key::Keys;
        let pk = Keys::generate().public_key().to_hex();
        assert!(compute_onchain_zap_outputs(&[], &pk, 329).is_err());
        let outs = compute_onchain_zap_outputs(&[], &pk, 330).expect("330 sat P2TR valid");
        assert_eq!(outs.len(), 1);
        assert_eq!(outs[0].amount_sats, 330);
        assert!(outs[0].taproot_address.starts_with("bc1p"));
    }
}
