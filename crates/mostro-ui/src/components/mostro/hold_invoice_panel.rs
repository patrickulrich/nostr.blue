//! Multi-rail Mostro Hold Invoice & Anti-Abuse Bond Invoice payment panel.
//!
//! Integrates `WalletPaymentCoordinator` + `WalletRailPicker` so sellers & bond
//! payers can pay via NWC (recommended), WebLN, Cashu → Lightning melt (with
//! live fee-reserve preview + amber HTLC-timeout advisory, `#[cfg(feature = "cashu")]`),
//! or QR / Copy / OS `lightning:` handoff (`#[cfg(feature = "external_payment_uris")]`).
//!
//! Preserves strict `utils::bolt11::validate_invoice` network + amount bounds
//! verification and NEVER auto-retries on `CoordinatorPayOutcome::Ambiguous`.

#[cfg(feature = "cashu")]
use crate::components::icons::WalletIcon;
use crate::components::icons::{
    AlertTriangleIcon, BoltIcon, ClockIcon, RefreshIcon, ShieldIcon,
};
use crate::components::{CopyButton, QrCodeSvg, WalletRailPicker};
use crate::services::payments::asset::PaymentAsset;
use crate::services::payments::coordinator::{
    self, AvailableRailOption, CoordinatorPayOutcome, PaymentTarget, RailReadiness,
};
use crate::stores::mostro::i18n;
use crate::utils::format::format_sats_with_separator;
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostrblue_protocol::wallet_keys::rail_ids;
use std::time::Duration;

#[derive(Props, Clone, PartialEq)]
pub struct HoldInvoicePanelProps {
    pub invoice: String,
    pub updated_at: Option<i64>,
    #[props(default = false)]
    pub is_bond: bool,
    /// Order satoshi amount (if known). Seller hold invoices carry
    /// `order.amount + order.fee`; bond invoices use this notional amount with
    /// daemon `bond_amount_pct` / `bond_base_amount_sats` to sanity-bound the bond.
    #[props(default = None)]
    pub expected_order_sats: Option<u64>,
    /// Role-aware bond notional in satoshis resolved via
    /// `nostrblue_mostro::resolve_mostro_bond_notional_sats` (maker: range max_fiat
    /// with premium=0 / fixed sats / market single with premium=0; taker: fixed sats
    /// or taken fiat slice with premium).
    #[props(default = None)]
    pub bond_notional_sats: Option<u64>,
    /// Optional hosting daemon config (resolved via `resolve_daemon_for_trade`) so
    /// network, fee, and bond checks stay pinned to the trade's daemon.
    #[props(default = None)]
    pub daemon_config: Option<crate::stores::mostro::node_config::MostroNodeConfig>,
}

/// Isolated 1-second leaf component so hold-invoice countdown ticks live
/// without re-rendering the QR SVG, and stops cleanly once expired.
#[component]
fn HoldInvoiceCountdown(
    deadline_secs: i64,
    expiry_label: &'static str,
    expired_label: &'static str,
) -> Element {
    let mut now_secs = use_signal(|| crate::platform::timestamp::now_secs() as i64);
    use_future(move || async move {
        loop {
            if *now_secs.peek() >= deadline_secs {
                break;
            }
            crate::platform::timer::sleep(Duration::from_secs(1)).await;
            let now = crate::platform::timestamp::now_secs() as i64;
            now_secs.set(now);
            if now >= deadline_secs {
                break;
            }
        }
    });
    let remaining = (deadline_secs - *now_secs.read()).max(0);
    if remaining > 0 {
        rsx! {
            div { class: "p-2.5 bg-amber-500/10 border border-amber-500/25 rounded-xl flex items-center gap-2",
                ClockIcon { class: "w-3.5 h-3.5 text-amber-600 dark:text-amber-400 shrink-0".to_string() }
                p { class: "text-xs text-amber-700 dark:text-amber-300 font-medium tabular-nums",
                    "{expiry_label}: {format_countdown(remaining)}"
                }
            }
        }
    } else {
        rsx! {
            div { class: "p-2.5 bg-destructive/10 border border-destructive/25 rounded-xl flex items-center gap-2",
                AlertTriangleIcon { class: "w-3.5 h-3.5 text-destructive shrink-0".to_string() }
                p { class: "text-xs text-destructive font-medium",
                    "{expired_label}"
                }
            }
        }
    }
}

fn currencies_for_lnd_networks(lnd_networks: &[String]) -> Vec<lightning_invoice::Currency> {
    if lnd_networks.is_empty() {
        return vec![lightning_invoice::Currency::Bitcoin];
    }
    let mut out = Vec::new();
    for net in lnd_networks {
        let mapped = match net.to_ascii_lowercase().as_str() {
            "mainnet" | "bitcoin" => Some(lightning_invoice::Currency::Bitcoin),
            "testnet" | "testnet3" | "testnet4" => Some(lightning_invoice::Currency::BitcoinTestnet),
            "signet" => Some(lightning_invoice::Currency::Signet),
            "regtest" => Some(lightning_invoice::Currency::Regtest),
            "simnet" => Some(lightning_invoice::Currency::Simnet),
            _ => None,
        };
        if let Some(c) = mapped
            && !out.contains(&c)
        {
            out.push(c);
        }
    }
    if out.is_empty() {
        out.push(lightning_invoice::Currency::Bitcoin);
    }
    out
}

const MAX_BOND_INVOICE_ABSOLUTE_SATS: u64 = 5_000_000;

#[allow(clippy::too_many_arguments)]
fn validate_hold_invoice(
    inv: &str,
    allowed_currencies: &[lightning_invoice::Currency],
    is_bond: bool,
    expected_order_sats: Option<u64>,
    bond_notional_sats: Option<u64>,
    daemon_fee_rate: Option<f64>,
    bond_amount_pct: Option<f64>,
    bond_base_amount_sats: Option<u64>,
) -> Result<u64, String> {
    let parsed = crate::utils::bolt11::validate_invoice(
        inv,
        crate::utils::bolt11::InvoiceExpectation {
            allowed_currencies: Some(allowed_currencies),
            ..Default::default()
        },
    )?;
    let amount_msats = parsed
        .amount_milli_satoshis()
        .filter(|&m| m > 0)
        .ok_or_else(|| "Invoice has no non-zero satoshi amount".to_string())?;
    if !amount_msats.is_multiple_of(1000) {
        return Err(format!(
            "Invoice carries sub-satoshi amount ({amount_msats} msats); whole satoshis required"
        ));
    }
    let sats = amount_msats / 1000;
    if is_bond {
        // Bound bond invoices against the daemon's exact formula
        // (`mostro/src/app/bond/math.rs::compute_bond_amount`):
        // `max((notional_sats * bond_amount_pct).round(), bond_base_amount_sats)`
        // (never `.ceil()`, never adding `order.fee`) + 15% FX/rounding drift
        // tolerance (min 50 sats), capped by an absolute safety ceiling.
        if sats > MAX_BOND_INVOICE_ABSOLUTE_SATS {
            return Err(format!(
                "Bond invoice ({} sats) exceeds safety ceiling ({} sats)",
                format_sats_with_separator(sats),
                format_sats_with_separator(MAX_BOND_INVOICE_ABSOLUTE_SATS),
            ));
        }
        let valid_pct = match bond_amount_pct {
            Some(raw) if raw.is_finite() && (0.0..=1.0).contains(&raw) => Some(raw),
            Some(raw) => {
                return Err(format!(
                    "Invalid daemon bond_amount_pct ({raw}); refusing bond invoice"
                ));
            }
            None => None,
        };
        let notional = bond_notional_sats
            .filter(|&s| s > 0)
            .or_else(|| expected_order_sats.filter(|&s| s > 0));
        let pct_bond = match (valid_pct, notional) {
            (Some(pct), Some(n)) if pct > 0.0 => Some(((n as f64) * pct).round() as u64),
            _ => None,
        };
        let base_bond = bond_base_amount_sats;
        // Always enforce `bond_base_amount_sats` ceiling whenever no active
        // positive percentage rate applies (including when `notional` is known
        // and `bond_amount_pct` is `None` or `Some(0.0)` — `W1-P1-16`).
        // Only leave `expected_bond` unbounded by `base_bond` when a positive
        // percentage rate IS active (`valid_pct > 0`) AND `notional` is unknown.
        let expected_bond = match (pct_bond, base_bond) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) if valid_pct.is_none_or(|p| p == 0.0) => Some(b),
            _ => None,
        };
        if let Some(exp) = expected_bond
            && exp > 0
        {
            let max_bond = exp
                .saturating_add(((exp as f64) * 0.15).ceil().max(50.0) as u64)
                .min(MAX_BOND_INVOICE_ABSOLUTE_SATS);
            if sats > max_bond {
                return Err(format!(
                    "Bond invoice ({} sats) exceeds expected daemon bond ceiling ({} sats)",
                    format_sats_with_separator(sats),
                    format_sats_with_separator(max_bond),
                ));
            }
        }
    } else if let Some(order_sats) = expected_order_sats
        && order_sats > 0
    {
        let max_fee_rate = daemon_fee_rate
            .filter(|r| r.is_finite() && *r >= 0.0 && *r <= 0.25)
            .map(|r| r + 0.02)
            .unwrap_or(0.10);
        let max_expected = order_sats.saturating_add(
            ((order_sats as f64) * max_fee_rate).ceil().max(10.0) as u64,
        );
        if sats < order_sats || sats > max_expected {
            return Err(format!(
                "Invoice amount ({} sats) outside expected range ({}..={} sats)",
                format_sats_with_separator(sats),
                format_sats_with_separator(order_sats),
                format_sats_with_separator(max_expected),
            ));
        }
    }
    Ok(sats)
}

#[component]
pub fn HoldInvoicePanel(props: HoldInvoicePanelProps) -> Element {
    let toast = consume_toast();
    let mut paying = use_signal(|| false);
    let mut pay_error = use_signal(|| Option::<String>::None);
    let mut ambiguous_warning = use_signal(|| Option::<String>::None);
    let mut htlc_sent_info = use_signal(|| Option::<String>::None);
    let mut refreshing_nwc = use_signal(|| false);
    let mut selected_rail = use_signal(|| Option::<String>::None);
    #[cfg(feature = "cashu")]
    let mut selected_cashu_mint = use_signal(String::new);
    #[cfg(feature = "cashu")]
    let mut melt_preview = use_signal(|| Option::<coordinator::CashuMeltPreview>::None);
    #[cfg(feature = "cashu")]
    let mut previewing_melt = use_signal(|| false);

    // Auto-refresh NWC balance once on mount when NWC is connected so the user
    // never sees a stale insufficient-balance warning.
    use_effect(move || {
        if crate::stores::nwc_store::is_connected() {
            spawn(async move {
                let _ = crate::stores::nwc_store::refresh_balance().await;
            });
        }
    });

    // Reset per-invoice state cleanly when a fresh hold invoice arrives.
    {
        let inv_key = props.invoice.clone();
        let mut last_inv = use_signal(|| props.invoice.clone());
        use_effect(use_reactive!(|inv_key| {
            if *last_inv.peek() != inv_key {
                last_inv.set(inv_key);
                paying.set(false);
                pay_error.set(None);
                ambiguous_warning.set(None);
                htlc_sent_info.set(None);
                #[cfg(feature = "cashu")]
                {
                    melt_preview.set(None);
                    previewing_melt.set(false);
                }
            }
        }));
    }

    let header = if props.is_bond {
        i18n::tr("mostro.pay_bond")
    } else {
        "Escrow Hold Invoice".to_string()
    };
    let help_text = if props.is_bond {
        "Anti-abuse collateral held during the trade. Released on success, slashed if you lose a dispute."
    } else {
        "Pay this hold invoice to lock Bitcoin in Mostro escrow. Funds remain locked until you release or the trade cancels."
    };

    let active_node_info = crate::stores::mostro::MOSTRO_NODE_INFO.read().clone();
    let active_node_cfg = crate::stores::mostro::node_config::try_get();
    let use_active_info = props.daemon_config.as_ref().is_none_or(|dc| {
        active_node_cfg
            .as_ref()
            .is_some_and(|ac| ac.pubkey.eq_ignore_ascii_case(&dc.pubkey))
    });
    let node_info = if use_active_info {
        active_node_info
    } else {
        None
    };
    let node_cfg = props.daemon_config.clone().or(active_node_cfg);

    let expiry_window_secs = if props.is_bond {
        node_info
            .as_ref()
            .and_then(|i| i.hold_invoice_expiration_window.or(i.expiration_seconds))
            .or_else(|| {
                node_cfg
                    .as_ref()
                    .and_then(|c| c.hold_invoice_expiration_window.or(c.expiration_seconds))
            })
            .unwrap_or(900)
    } else {
        node_info
            .as_ref()
            .and_then(|i| i.expiration_seconds.or(i.hold_invoice_expiration_window))
            .or_else(|| {
                node_cfg
                    .as_ref()
                    .and_then(|c| c.expiration_seconds.or(c.hold_invoice_expiration_window))
            })
            .unwrap_or(900)
    };

    let decoded_expiry_deadline = props
        .invoice
        .parse::<lightning_invoice::Bolt11Invoice>()
        .ok()
        .and_then(|inv| {
            let issued = inv.duration_since_epoch().as_secs() as i64;
            let ttl = inv.expiry_time().as_secs() as i64;
            if ttl > 0 { Some(issued + ttl) } else { None }
        });
    let deadline_secs = decoded_expiry_deadline
        .or_else(|| props.updated_at.map(|updated| updated + expiry_window_secs as i64));

    let expiry_label = if props.is_bond {
        "Time remaining to pay bond"
    } else {
        "Time remaining to pay escrow"
    };
    let expired_label = if props.is_bond {
        "Bond invoice may have expired. Check the trade status before paying."
    } else {
        "Hold invoice may have expired. Refresh trade status before paying."
    };

    let daemon_fee_rate = node_info
        .as_ref()
        .and_then(|info| info.fee)
        .or_else(|| node_cfg.as_ref().and_then(|c| c.fee));
    let lnd_networks: Vec<String> = node_info
        .as_ref()
        .map(|i| i.lnd_networks.clone())
        .filter(|v| !v.is_empty())
        .or_else(|| node_cfg.as_ref().map(|c| c.lnd_networks.clone()))
        .unwrap_or_default();
    let allowed_currencies = currencies_for_lnd_networks(&lnd_networks);

    let bond_amount_pct = node_info
        .as_ref()
        .and_then(|i| i.bond_amount_pct)
        .or_else(|| node_cfg.as_ref().and_then(|c| c.bond_amount_pct));
    let bond_base_amount_sats = node_info
        .as_ref()
        .and_then(|i| i.bond_base_amount_sats)
        .or_else(|| node_cfg.as_ref().and_then(|c| c.bond_base_amount_sats));

    let validated_sats = validate_hold_invoice(
        &props.invoice,
        &allowed_currencies,
        props.is_bond,
        props.expected_order_sats,
        props.bond_notional_sats,
        daemon_fee_rate,
        bond_amount_pct,
        bond_base_amount_sats,
    );
    let invoice_sats = validated_sats.as_ref().ok().copied();
    let invoice_problem = validated_sats.err();

    let payment_target = PaymentTarget {
        amount_sats: invoice_sats.unwrap_or(0),
        bolt11: Some(props.invoice.clone()),
        allow_pay_later: false,
        allowed_currencies: Some(allowed_currencies.clone()),
        ..Default::default()
    };

    // Build hold-invoice-compatible wallet options from WalletPaymentCoordinator.
    let mut rail_options: Vec<AvailableRailOption> =
        coordinator::evaluate_available_rails(&payment_target)
            .into_iter()
            .filter(|opt| {
                matches!(
                    opt.rail_id.as_str(),
                    rail_ids::NWC | rail_ids::WEBLN | rail_ids::EXTERNAL_QR
                ) || (cfg!(feature = "spark") && opt.rail_id == rail_ids::SPARK)
                    || (cfg!(feature = "cashu") && opt.rail_id == rail_ids::CASHU_LIGHTNING)
            })
            .collect();
    if !rail_options
        .iter()
        .any(|o| o.rail_id == rail_ids::EXTERNAL_QR)
    {
        let qr_subtitle = if cfg!(feature = "external_payment_uris") {
            "QR code, copy invoice, or open in external Lightning wallet"
        } else {
            "Scan QR code or copy BOLT11 invoice into your Lightning wallet"
        };
        rail_options.push(AvailableRailOption {
            rail_id: rail_ids::EXTERNAL_QR.to_string(),
            label: "QR / External Wallet".to_string(),
            short_label: "QR / Copy Invoice".to_string(),
            readiness: RailReadiness::Ready {
                balance: None,
                subtitle: qr_subtitle.to_string(),
            },
            selected_mint: None,
        });
    }

    // Prefer NWC > WebLN > QR as initial default (never silently default to Cashu melt
    // for hold invoices due to mint HTLC timeout limits; user explicitly picks Cashu).
    let effective_rail = selected_rail
        .read()
        .clone()
        .filter(|id| rail_options.iter().any(|o| &o.rail_id == id))
        .unwrap_or_else(|| {
            rail_options
                .iter()
                .find(|o| o.rail_id == rail_ids::NWC && o.readiness.is_ready())
                .or_else(|| {
                    rail_options
                        .iter()
                        .find(|o| o.rail_id == rail_ids::WEBLN && o.readiness.is_ready())
                })
                .or_else(|| {
                    rail_options
                        .iter()
                        .find(|o| o.rail_id == rail_ids::EXTERNAL_QR)
                })
                .map(|o| o.rail_id.clone())
                .unwrap_or_else(|| rail_ids::EXTERNAL_QR.to_string())
        });

    #[cfg(feature = "cashu")]
    let cashu_mints = nostrblue_core::lifecycle::mostro_host_port()
        .map(|p| p.cashu_mints())
        .unwrap_or_default();
    #[cfg(feature = "cashu")]
    let active_cashu_mint: Option<String> = {
        let cur = selected_cashu_mint.read().clone();
        if !cur.is_empty() && cashu_mints.iter().any(|m| m == &cur) {
            Some(cur)
        } else {
            rail_options
                .iter()
                .find(|o| o.rail_id == rail_ids::CASHU_LIGHTNING)
                .and_then(|o| o.selected_mint.clone())
                .or_else(|| cashu_mints.first().cloned())
        }
    };

    let selected_option = rail_options
        .iter()
        .find(|o| o.rail_id == effective_rail)
        .cloned();
    let selected_is_ready = selected_option
        .as_ref()
        .is_some_and(|o| o.readiness.is_ready());
    let has_ambiguous = ambiguous_warning.read().is_some();

    let execute_electronic_payment = {
        let inv = props.invoice.clone();
        let allowed_for_click = allowed_currencies.clone();
        let is_bond = props.is_bond;
        let expected_order_sats = props.expected_order_sats;
        let bond_notional_sats = props.bond_notional_sats;
        let fee_rate = daemon_fee_rate;
        let bond_pct = bond_amount_pct;
        let bond_base = bond_base_amount_sats;
        let rail_id = effective_rail.clone();
        let target_clone = payment_target.clone();
        #[cfg(feature = "cashu")]
        let mint_opt = active_cashu_mint.clone();
        #[cfg(not(feature = "cashu"))]
        let mint_opt: Option<String> = None;

        move |_| {
            if *paying.peek() || ambiguous_warning.peek().is_some() {
                return;
            }
            if let Err(e) = validate_hold_invoice(
                &inv,
                &allowed_for_click,
                is_bond,
                expected_order_sats,
                bond_notional_sats,
                fee_rate,
                bond_pct,
                bond_base,
            ) {
                pay_error.set(Some(format!("Refusing to pay: {e}")));
                return;
            }
            paying.set(true);
            pay_error.set(None);
            htlc_sent_info.set(None);
            let rail_id = rail_id.clone();
            let target = target_clone.clone();
            let mint = mint_opt.clone();
            #[cfg(feature = "cashu")]
            let preview_for_pay = melt_preview
                .peek()
                .clone()
                .filter(|p| mint.as_deref() == Some(p.mint_url.as_str()));
            spawn(async move {
                let outcome = {
                    #[cfg(feature = "cashu")]
                    if rail_id == rail_ids::CASHU_LIGHTNING
                        && let Some(prev) = preview_for_pay
                    {
                        melt_preview.set(None);
                        coordinator::pay_lightning_melt_with_preview(&target, &prev).await
                    } else {
                        coordinator::pay_via_rail(&rail_id, &target, mint.as_deref()).await
                    }
                    #[cfg(not(feature = "cashu"))]
                    {
                        coordinator::pay_via_rail(&rail_id, &target, mint.as_deref()).await
                    }
                };
                match outcome {
                    CoordinatorPayOutcome::Paid { fee, .. } => {
                        let desc = match fee {
                            Some(f) if f.minor_units > 0 => format!(
                                "Hold invoice locked via wallet (routing fee: {}).",
                                f.format_exact()
                            ),
                            _ => "Hold invoice accepted/locked via connected wallet.".to_string(),
                        };
                        htlc_sent_info.set(Some(desc.clone()));
                        toast.success(
                            "Payment sent".to_string(),
                            ToastOptions::new()
                                .description(desc)
                                .duration(Duration::from_secs(4)),
                        );
                    }
                    CoordinatorPayOutcome::Ambiguous { reason, .. } => {
                        // NEVER auto-retry — payment may already be locked in-flight.
                        if rail_id == rail_ids::NWC {
                            htlc_sent_info.set(Some(
                                "HTLC sent — waiting for Mostro lock confirmation; wallets show Hold Invoices as Pending until release/cancel."
                                    .to_string(),
                            ));
                        }
                        ambiguous_warning.set(Some(reason));
                    }
                    CoordinatorPayOutcome::Failed { reason, .. } => {
                        pay_error.set(Some(reason));
                    }
                }
                paying.set(false);
            });
        }
    };

    rsx! {
        div { class: "p-4 sm:p-5 bg-card border border-border rounded-2xl space-y-3.5",
            div { class: "flex items-start justify-between gap-2",
                div { class: "space-y-0.5",
                    div { class: "flex items-center gap-2",
                        BoltIcon { class: "w-4 h-4 text-amber-500 shrink-0".to_string() }
                        h3 { class: "text-sm font-semibold text-foreground", "{header}" }
                    }
                    p { class: "text-xs text-muted-foreground leading-relaxed", "{help_text}" }
                }
                if let Some(sats) = invoice_sats {
                    span { class: "px-2.5 py-1 rounded-full bg-amber-500/12 text-amber-700 dark:text-amber-300 border border-amber-500/25 text-xs font-mono font-semibold tabular-nums shrink-0",
                        "{format_sats_with_separator(sats)} sats"
                    }
                }
            }

            if let Some(deadline) = deadline_secs {
                for (expiry_label, expired_label) in std::iter::once((expiry_label, expired_label)) {
                    HoldInvoiceCountdown {
                        key: "{deadline}",
                        deadline_secs: deadline,
                        expiry_label,
                        expired_label,
                    }
                }
            } else {
                p { class: "text-xs text-muted-foreground",
                    "Expires in ~15 minutes if unpaid (daemon-dependent)."
                }
            }

            // Persistent all-rail Hold-Invoice HTLC compatibility advisory
            div { class: "p-2.5 rounded-xl bg-muted/40 border border-border/70 text-[11px] text-muted-foreground flex items-start gap-2",
                ShieldIcon { class: "w-3.5 h-3.5 text-amber-500 shrink-0 mt-0.5".to_string() }
                p { class: "leading-relaxed",
                    "Hold invoices lock funds via a Lightning HTLC without settling immediately — your wallet will display this payment as "
                    strong { class: "text-foreground", "Pending" }
                    " until the trade releases or cancels. Use an HTLC-compatible wallet (Phoenix, Zeus, Alby/NWC, Breez, or LND/CLN)."
                }
            }

            // Multi-rail wallet selector (NWC, WebLN, Cashu → Lightning, QR / Copy)
            WalletRailPicker {
                options: rail_options.clone(),
                selected_rail: Some(effective_rail.clone()),
                asset: Some(PaymentAsset::BtcSats),
                compact: true,
                on_select: move |next_rail: String| {
                    pay_error.set(None);
                    selected_rail.set(Some(next_rail));
                },
            }

            if effective_rail == rail_ids::NWC && crate::stores::nwc_store::is_connected() {
                div { class: "flex items-center justify-between gap-2 text-xs px-3 py-2 rounded-xl bg-muted/30 border border-border/70",
                    span { class: "text-muted-foreground",
                        "NWC balance refreshed from wallet before paying."
                    }
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1 text-primary hover:underline font-medium shrink-0 cursor-pointer disabled:opacity-50",
                        disabled: *refreshing_nwc.read(),
                        onclick: move |_| {
                            if *refreshing_nwc.peek() {
                                return;
                            }
                            refreshing_nwc.set(true);
                            spawn(async move {
                                let _ = crate::stores::nwc_store::refresh_balance().await;
                                refreshing_nwc.set(false);
                            });
                        },
                        RefreshIcon { class: "w-3 h-3".to_string() }
                        if *refreshing_nwc.read() {
                            "Refreshing…"
                        } else {
                            {i18n::tr("common.refresh")}
                        }
                    }
                }
            }

            if let Some(ref info_msg) = *htlc_sent_info.read() {
                div { class: "p-3 rounded-xl border border-emerald-500/35 bg-emerald-500/10 text-xs text-emerald-800 dark:text-emerald-300",
                    "{info_msg}"
                }
            }

            // Ambiguous payment lock-out banner (no auto-retry!)
            if let Some(ref amb) = *ambiguous_warning.read() {
                div { class: "p-3 rounded-xl border border-amber-500/40 bg-amber-500/10 text-xs text-amber-800 dark:text-amber-300 space-y-1",
                    div { class: "flex items-center gap-1.5 font-semibold",
                        AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                        span { "HTLC Pending Confirmation — Do Not Retry Yet" }
                    }
                    p { "{amb}" }
                    p { class: "text-[11px] opacity-90",
                        "Hold invoices stay Pending in wallets until released or canceled. Tap Sync above to confirm whether Mostro locked the escrow before trying another rail."
                    }
                }
            }

            // Selected Rail Action Body
            if effective_rail == rail_ids::EXTERNAL_QR {
                div { class: "flex flex-col items-center gap-3 pt-1",
                    div { class: "relative bg-white rounded-2xl p-3 border border-border/50 shadow-xs",
                        div {
                            class: if invoice_problem.is_some() { "blur-sm opacity-30 pointer-events-none select-none" } else { "" },
                            QrCodeSvg {
                                value: props.invoice.clone(),
                                label: "Hold invoice QR code".to_string(),
                                class: "w-[200px] h-[200px]".to_string(),
                            }
                        }
                        if invoice_problem.is_some() {
                            div { class: "absolute inset-0 flex items-center justify-center p-3 text-center",
                                span { class: "px-2.5 py-1 rounded-lg bg-destructive text-destructive-foreground text-xs font-semibold shadow",
                                    "Invoice blocked — see error below"
                                }
                            }
                        }
                    }

                    if invoice_problem.is_none() {
                        div { class: "flex gap-2 w-full",
                            {
                                #[cfg(feature = "external_payment_uris")]
                                {
                                    let invoice_clone = props.invoice.clone();
                                    rsx! {
                                        button {
                                            r#type: "button",
                                            class: "flex-1 px-3.5 py-2.5 bg-primary text-primary-foreground hover:bg-primary/90 rounded-xl text-xs font-semibold transition cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed",
                                            disabled: has_ambiguous,
                                            onclick: move |_| {
                                                let inv = invoice_clone.clone();
                                                spawn(async move {
                                                    let _ = crate::platform::lightning::open_lightning_invoice(&inv).await;
                                                });
                                            },
                                            "Open in Lightning Wallet"
                                        }
                                    }
                                }
                                #[cfg(not(feature = "external_payment_uris"))]
                                {
                                    rsx! {}
                                }
                            }
                            CopyButton {
                                value: props.invoice.clone(),
                                class: "flex-1 px-3.5 py-2.5 border border-border bg-background hover:bg-accent rounded-xl text-xs font-semibold transition".to_string(),
                            }
                        }

                        p { class: "text-[11px] font-mono text-muted-foreground text-center break-all select-all",
                            {props.invoice.chars().take(52).collect::<String>()}
                            "…"
                        }
                    }
                }
            } else {
                div { class: "space-y-3 pt-1",
                    // Spark hold-invoice advisory
                    {
                        #[cfg(feature = "spark")]
                        {
                            if effective_rail == rail_ids::SPARK {
                                rsx! {
                                    div { class: "p-3 rounded-xl border border-amber-500/35 bg-amber-500/10 text-xs text-amber-800 dark:text-amber-300 space-y-1.5",
                                        div { class: "flex items-center gap-1.5 font-semibold",
                                            AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                                            span { "Spark Hold-Invoice Advisory" }
                                        }
                                        p { class: "leading-relaxed",
                                            "Mostro hold invoices lock funds until trade release or cancellation. Spark Lightning swap operators may time out long-held HTLCs; if a swap times out, sats return to your Spark balance. NWC or a direct node is recommended for extended escrow holds."
                                        }
                                    }
                                }
                            } else {
                                rsx! {}
                            }
                        }
                        #[cfg(not(feature = "spark"))]
                        {
                            rsx! {}
                        }
                    }
                    // Cashu → Lightning melt advisory + mint picker + live fee preview
                    {
                        #[cfg(feature = "cashu")]
                        {
                            if effective_rail == rail_ids::CASHU_LIGHTNING {
                                let preview_snap = melt_preview.read().clone();
                                let mint_str = active_cashu_mint.clone().unwrap_or_default();
                                let inv_for_preview = props.invoice.clone();
                                rsx! {
                                    div { class: "p-3 rounded-xl border border-amber-500/35 bg-amber-500/10 text-xs text-amber-800 dark:text-amber-300 space-y-1.5",
                                        div { class: "flex items-center gap-1.5 font-semibold",
                                            AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                                            span { "Cashu Mint Hold-Invoice HTLC Advisory" }
                                        }
                                        p { class: "leading-relaxed",
                                            "Mostro hold invoices remain pending until the trade finishes or cancels. Some Cashu mints time out outgoing Lightning payments after 1–5 minutes; if timed out, your proofs remain safe at the mint. NWC or a direct Lightning wallet is recommended for longer holds."
                                        }
                                    }

                                    if cashu_mints.len() > 1 {
                                        div { class: "flex items-center justify-between gap-2 text-xs",
                                            label { class: "text-muted-foreground font-medium", "Melt Mint" }
                                            select {
                                                class: "px-2.5 py-1.5 rounded-xl border border-border bg-background text-xs text-foreground max-w-[240px]",
                                                value: "{mint_str}",
                                                onchange: move |e| {
                                                    selected_cashu_mint.set(e.value());
                                                    melt_preview.set(None);
                                                },
                                                for m in cashu_mints.iter() {
                                                    {
                                                        let bal = nostrblue_core::lifecycle::mostro_host_port()
                                                            .map(|p| p.cashu_mint_spendable_balance(m))
                                                            .unwrap_or(0);
                                                        let short = m.trim_start_matches("https://").trim_end_matches('/');
                                                        let bal_fmt = format_sats_with_separator(bal);
                                                        rsx! {
                                                            option { key: "{m}", value: "{m}", "{short} ({bal_fmt} sats)" }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }

                                    div { class: "p-3 rounded-xl border border-border bg-muted/30 flex items-center justify-between gap-2 text-xs flex-wrap",
                                        if let Some(ref prev) = preview_snap {
                                            div { class: "space-y-0.5 tabular-nums",
                                                p { class: "font-semibold text-foreground",
                                                    "Quote: {format_sats_with_separator(prev.amount_sats)} sats + {format_sats_with_separator(prev.fee_reserve_sats)} sats max fee reserve"
                                                }
                                                p { class: "text-[11px] text-muted-foreground",
                                                    "Unused fee reserve is returned as change proofs by the mint. Paying reuses this exact quote."
                                                }
                                            }
                                        } else {
                                            span { class: "text-muted-foreground",
                                                "Preview mint routing fee reserve before melting proofs."
                                            }
                                        }
                                        button {
                                            r#type: "button",
                                            class: "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium transition cursor-pointer disabled:opacity-50 shrink-0",
                                            disabled: *previewing_melt.read() || mint_str.is_empty() || invoice_problem.is_some(),
                                            onclick: move |_| {
                                                let m = mint_str.clone();
                                                let inv = inv_for_preview.clone();
                                                previewing_melt.set(true);
                                                pay_error.set(None);
                                                spawn(async move {
                                                    match coordinator::preview_cashu_melt(&m, &inv).await {
                                                        Ok(p) => melt_preview.set(Some(p)),
                                                        Err(e) => pay_error.set(Some(format!("Fee preview failed: {e}"))),
                                                    }
                                                    previewing_melt.set(false);
                                                });
                                            },
                                            WalletIcon { class: "w-3.5 h-3.5".to_string() }
                                            if *previewing_melt.read() { "Quoting…" } else if preview_snap.is_some() { "Refresh Quote" } else { "Preview Fee" }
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

                    div { class: "flex gap-2",
                        button {
                            r#type: "button",
                            class: "flex-1 px-4 py-2.5 bg-emerald-600 hover:bg-emerald-700 text-white rounded-xl text-sm font-semibold transition cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed",
                            disabled: *paying.read()
                                || !selected_is_ready
                                || invoice_problem.is_some()
                                || has_ambiguous,
                            onclick: execute_electronic_payment,
                            if *paying.read() {
                                "Sending HTLC…"
                            } else if let Some(sats) = invoice_sats {
                                {
                                    let fmt = format_sats_with_separator(sats);
                                    if effective_rail == rail_ids::CASHU_LIGHTNING {
                                        format!("Melt Cashu ({fmt} sats)")
                                    } else if effective_rail == rail_ids::WEBLN {
                                        format!("Pay {fmt} sats via WebLN")
                                    } else if effective_rail == rail_ids::SPARK {
                                        format!("Pay {fmt} sats via Spark")
                                    } else {
                                        format!("Pay {fmt} sats via NWC")
                                    }
                                }
                            } else if props.is_bond {
                                {i18n::tr("mostro.pay_bond")}
                            } else {
                                "Pay Hold Invoice"
                            }
                        }
                        if invoice_problem.is_none() {
                            CopyButton {
                                value: props.invoice.clone(),
                                class: "px-3.5 py-2.5 border border-border bg-background hover:bg-accent rounded-xl text-xs font-medium".to_string(),
                            }
                        }
                    }
                }
            }

            if let Some(err) = pay_error.read().as_ref() {
                p { class: "text-xs text-destructive text-center", "{err}" }
            } else if let Some(problem) = invoice_problem.as_ref() {
                p { class: "text-xs text-destructive text-center", "Refusing to pay: {problem}" }
            }
        }
    }
}

fn format_countdown(secs: i64) -> String {
    if secs <= 0 {
        return "expired".to_string();
    }
    let hours = secs / 3600;
    let minutes = (secs % 3600) / 60;
    let seconds = secs % 60;
    if hours > 0 {
        format!("{hours}h {minutes}m {seconds}s")
    } else if minutes > 0 {
        format!("{minutes}m {seconds}s")
    } else {
        format!("{seconds}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bitcoin::hashes::{sha256::Hash as Sha256, Hash as _};
    use lightning_invoice::{Currency, InvoiceBuilder, PaymentSecret};

    fn make_bolt11(currency: Currency, amount_msats: u64) -> String {
        let sk = bitcoin::secp256k1::SecretKey::from_slice(&[0x19; 32]).unwrap();
        let secp = bitcoin::secp256k1::Secp256k1::new();
        let now = std::time::Duration::from_secs(crate::platform::timestamp::now_secs());
        InvoiceBuilder::new(currency)
            .description("mostro hold test".into())
            .payment_hash(Sha256::hash(b"mostro-hold-test"))
            .payment_secret(PaymentSecret([0x44; 32]))
            .duration_since_epoch(now)
            .expiry_time(std::time::Duration::from_secs(900))
            .min_final_cltv_expiry_delta(144)
            .amount_milli_satoshis(amount_msats)
            .build_raw()
            .unwrap()
            .sign(|msg| Ok::<_, ()>(secp.sign_ecdsa_recoverable(msg, &sk)))
            .unwrap()
            .to_string()
    }

    #[test]
    fn hold_invoice_rejects_sub_satoshi_msats() {
        let inv = make_bolt11(Currency::Bitcoin, 10_000_500);
        let err = validate_hold_invoice(
            &inv,
            &[Currency::Bitcoin],
            false,
            Some(10_000),
            None,
            Some(0.006),
            None,
            None,
        )
        .unwrap_err();
        assert!(err.contains("sub-satoshi"), "unexpected error: {err}");
    }

    #[test]
    fn hold_invoice_accepts_exact_whole_satoshis() {
        let inv = make_bolt11(Currency::Bitcoin, 10_030_000);
        let sats = validate_hold_invoice(
            &inv,
            &[Currency::Bitcoin],
            false,
            Some(10_000),
            None,
            Some(0.006),
            None,
            None,
        )
        .unwrap();
        assert_eq!(sats, 10_030);
    }

    #[test]
    fn hold_invoice_allows_market_order_maker_bond_above_base_but_enforces_ceiling() {
        // Market-priced maker bond (`expected_trade_sats = None`) where percentage bond
        // exceeds `bond_base_amount_sats` (e.g., 15,000 sats vs 1,000 base) must pass (`C11`).
        let bond_15k = make_bolt11(Currency::Bitcoin, 15_000_000);
        let sats = validate_hold_invoice(
            &bond_15k,
            &[Currency::Bitcoin],
            true,
            None,
            None,
            Some(0.006),
            Some(0.10),
            Some(1_000),
        )
        .expect("market-order percentage bond above base must be allowed");
        assert_eq!(sats, 15_000);

        // With known notional trade sats = 100,000 and 10% bond (10,000), a 50,000 sat bond
        // far above the expected bond must still be rejected.
        let oversized = make_bolt11(Currency::Bitcoin, 50_000_000);
        assert!(
            validate_hold_invoice(
                &oversized,
                &[Currency::Bitcoin],
                true,
                Some(100_000),
                None,
                Some(0.006),
                Some(0.10),
                Some(1_000),
            )
            .is_err()
        );

        // W1-P1-16: When notional is known AND bond_amount_pct is None (or Some(0.0)),
        // `bond_base_amount_sats` ceiling MUST STILL be enforced (never skipped).
        assert!(
            validate_hold_invoice(
                &oversized,
                &[Currency::Bitcoin],
                true,
                None,
                Some(100_000),
                Some(0.006),
                None,
                Some(1_000),
            )
            .is_err(),
            "bond_base_amount_sats ceiling must apply when notional is Some and bond_amount_pct is None"
        );
        assert!(
            validate_hold_invoice(
                &oversized,
                &[Currency::Bitcoin],
                true,
                None,
                Some(100_000),
                Some(0.006),
                Some(0.0),
                Some(1_000),
            )
            .is_err(),
            "bond_base_amount_sats ceiling must apply when bond_amount_pct is 0.0"
        );
        let within_base = make_bolt11(Currency::Bitcoin, 1_100_000);
        assert_eq!(
            validate_hold_invoice(
                &within_base,
                &[Currency::Bitcoin],
                true,
                None,
                Some(100_000),
                Some(0.006),
                None,
                Some(1_000),
            )
            .unwrap(),
            1_100
        );

        // Malformed bond_amount_pct fails closed.
        assert!(
            validate_hold_invoice(
                &within_base,
                &[Currency::Bitcoin],
                true,
                None,
                Some(100_000),
                None,
                Some(f64::NAN),
                Some(1_000),
            )
            .is_err()
        );
        assert!(
            validate_hold_invoice(
                &within_base,
                &[Currency::Bitcoin],
                true,
                None,
                Some(100_000),
                None,
                Some(1.5),
                Some(1_000),
            )
            .is_err()
        );

        // Simnet currency mapping is recognized.
        assert_eq!(
            currencies_for_lnd_networks(&["simnet".to_string()]),
            vec![Currency::Simnet]
        );
    }
}
