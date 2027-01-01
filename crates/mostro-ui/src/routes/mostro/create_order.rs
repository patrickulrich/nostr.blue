//! Mostro Order Creation Studio (`/mostro/create?:relist`)
//!
//! Full `ComposerShell` contract (`on_submit`, `can_submit`, `is_submitting`, `error`,
//! `on_dismiss_error`, `Ctrl/Cmd + Enter`, `draft_badge`, `ComposerField`,
//! `ComposerSegmentedControl`), Emerald Buy / Amber Sell polarity, unified
//! 29-currency + `XSL` regional payment directory, `LocalDraftStore` autosave,
//! Quick-Relist (`?relist=<order_id>`), collapsible mobile Live Preview bar,
//! Cashu mint spendable balance check, net buyer sats invoice generation + full
//! daemon invoice validation, un-clamped `ExpirationPreset`, and live-row ACK merge.

use crate::components::composer::{
    ComposerCard, ComposerDraftBadge, ComposerField, ComposerSegmentedControl, ComposerShell,
    ComposerWidth, SegmentedOption,
};
use crate::components::icons::{
    AlertTriangleIcon, ChevronDownIcon, ScrupleIcon, ShieldIcon, WalletIcon,
};
use crate::components::mostro::{use_mostro_back_dismiss, ReceiveInvoicePicker};
use crate::components::{DaemonDiscoveryModal, PopoverBackdrop};
use crate::hooks::{calculate_multi_hash, use_unsaved_changes};
use crate::services::{btc_price, payments::yadio};
use crate::stores::auth_store;
use crate::stores::content::local_draft_store::{Draft, LocalDraftStore};
use crate::stores::mostro::i18n;
use crate::stores::mostro::nip78 as mostro_terms;
use crate::stores::mostro::trade_store::{Trade, TradeRole};
use crate::stores::mostro::{
    self, ensure_node_relays_connected, parse_node_pubkey, MostroKeyState, MOSTRO_KEYS,
};
use crate::stores::subscription_manager::{ReqWatcher, SubTarget, WatchEnd};
use crate::utils::format::format_sats_with_separator;
use dioxus::prelude::*;
use mostro_core::order::{Kind as MostroKind, SmallOrder, Status as MostroStatus};
use nostr::prelude::*;
use nostrblue_mostro::payment_methods::{payment_methods_for_currency, DIRECTORY_CURRENCIES};
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use serde::{Deserialize, Serialize};
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
enum OrderKind {
    Buy,
    Sell,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
enum ExpirationPreset {
    OneHour,
    SixHours,
    OneDay,
    ThreeDays,
    SevenDays,
}

impl ExpirationPreset {
    const ALL: &[(Self, &'static str)] = &[
        (Self::OneHour, "1h"),
        (Self::SixHours, "6h"),
        (Self::OneDay, "24h (Default)"),
        (Self::ThreeDays, "3d"),
        (Self::SevenDays, "7d"),
    ];

    fn hours(self) -> u64 {
        match self {
            Self::OneHour => 1,
            Self::SixHours => 6,
            Self::OneDay => 24,
            Self::ThreeDays => 72,
            Self::SevenDays => 168,
        }
    }

    fn secs(self) -> i64 {
        (self.hours() * 3600) as i64
    }

    fn as_tag(self) -> &'static str {
        match self {
            Self::OneHour => "1h",
            Self::SixHours => "6h",
            Self::OneDay => "24h",
            Self::ThreeDays => "3d",
            Self::SevenDays => "7d",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct MostroOrderDraft {
    order_kind: OrderKind,
    fiat_code: String,
    is_range: bool,
    fiat_amount: String,
    range_min: String,
    range_max: String,
    sats_amount: String,
    premium: String,
    payment_method: String,
    expiration: ExpirationPreset,
    saved_at: u64,
}

impl Draft for MostroOrderDraft {
    fn saved_at(&self) -> u64 {
        self.saved_at
    }
}

const MOSTRO_ORDER_DRAFTS: LocalDraftStore<MostroOrderDraft> =
    LocalDraftStore::new("mostro_order_draft");

fn toggle_payment_method_csv(current: &str, method: &str) -> String {
    let mut list: Vec<String> = current
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if let Some(pos) = list.iter().position(|m| m.eq_ignore_ascii_case(method)) {
        list.remove(pos);
    } else {
        list.push(method.to_string());
    }
    list.join(", ")
}

#[derive(Clone, PartialEq)]
enum CreateOrderKeyUiState {
    NotInitialized,
    Loading,
    Error(String),
    Ready,
}

#[component]
pub fn MostroCreateOrder(
    #[props(default)] relist: Option<String>,
    #[props(default)] currency: Option<String>,
) -> Element {
    let toast = consume_toast();
    // Auto-hydrate Mostro keys immediately once the user creates/imports a
    // Funding Key (or NIP-78 restores one) while viewing `/mostro/create`.
    use_effect(move || {
        let funds_ready = *nostrblue_core::stores::onboarding_keys::FUNDS_KEY_READY.read();
        if funds_ready && mostro::try_get().is_none() {
            mostro::keys::init();
        }
    });
    // Hydrate Mostro terms status on direct deep-link to `/mostro/create` (`H17`).
    use_effect(move || {
        if !auth_store::is_authenticated() {
            return;
        }
        if !*crate::stores::nostr_client::CLIENT_INITIALIZED.read() {
            return;
        }
        if mostro_terms::P2P_TERMS_ACCEPTED.read().is_some() {
            return;
        }
        spawn(async move {
            let _ = mostro_terms::check_p2p_terms_accepted().await;
        });
    });

    let key_ui_state = match &*MOSTRO_KEYS.read() {
        MostroKeyState::NotInitialized => CreateOrderKeyUiState::NotInitialized,
        MostroKeyState::Loading => CreateOrderKeyUiState::Loading,
        MostroKeyState::Error(e) => CreateOrderKeyUiState::Error(e.clone()),
        MostroKeyState::Ready(_) => CreateOrderKeyUiState::Ready,
    };
    let terms_accepted = *mostro_terms::P2P_TERMS_ACCEPTED.read();

    type CreateOrderSeed = (
        OrderKind,
        String,
        bool,
        String,
        String,
        String,
        String,
        String,
        String,
        ExpirationPreset,
        bool,
    );

    // Seed initial state from `?relist=<order_id>`, else `LocalDraftStore`, else defaults.
    let initial_seed: Option<CreateOrderSeed> = use_hook(|| {
        if let Some(ref oid) = relist
            && let Some(t) = mostro::find_by_order_id(oid)
        {
            let kind = if t.kind.eq_ignore_ascii_case("buy") {
                OrderKind::Buy
            } else {
                OrderKind::Sell
            };
            let is_rng = t.min_fiat.is_some() && t.max_fiat.is_some();
            let (fa, rmin, rmax) = if let (Some(mn), Some(mx)) = (t.min_fiat, t.max_fiat) {
                (String::new(), format!("{mn:.0}"), format!("{mx:.0}"))
            } else {
                (t.fiat_amount.clone(), String::new(), String::new())
            };
            let sats = if is_rng {
                "0".to_string()
            } else {
                t.sats_amount.unwrap_or(0).max(0).to_string()
            };
            let prem = if sats != "0" {
                "0".to_string()
            } else {
                (t.premium.round() as i64).to_string()
            };
            return Some((
                kind,
                t.fiat_code.to_uppercase(),
                is_rng,
                fa,
                rmin,
                rmax,
                sats,
                prem,
                t.payment_methods.join(", "),
                ExpirationPreset::OneDay,
                false,
            ));
        }
        if let Some(ref cur) = currency {
            let trimmed = cur.trim().to_uppercase();
            if !trimmed.is_empty() {
                let is_xsl = nostrblue_mostro::scruple::is_scruple_currency(&trimmed);
                return Some((
                    OrderKind::Sell,
                    trimmed,
                    false,
                    String::new(),
                    String::new(),
                    String::new(),
                    "0".to_string(),
                    "0".to_string(),
                    if is_xsl {
                        "Scruple L1 (On-Chain)".to_string()
                    } else {
                        String::new()
                    },
                    ExpirationPreset::OneDay,
                    false,
                ));
            }
        }
        let pk = auth_store::get_pubkey().unwrap_or_default();
        if !pk.is_empty()
            && let Some(draft) = MOSTRO_ORDER_DRAFTS.read(&[&pk])
        {
            return Some((
                draft.order_kind,
                draft.fiat_code,
                draft.is_range,
                draft.fiat_amount,
                draft.range_min,
                draft.range_max,
                draft.sats_amount,
                draft.premium,
                draft.payment_method,
                draft.expiration,
                true,
            ));
        }
        None
    });

    let mut order_kind = use_signal(|| {
        initial_seed
            .as_ref()
            .map(|s| s.0)
            .unwrap_or(OrderKind::Sell)
    });
    let mut fiat_code = use_signal(|| {
        initial_seed
            .as_ref()
            .map(|s| s.1.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(crate::stores::ui::p2p_settings::default_fiat_or_usd)
    });
    let mut show_suggestions = use_signal(|| false);
    let mut is_range = use_signal(|| initial_seed.as_ref().is_some_and(|s| s.2));
    let mut fiat_amount = use_signal(|| {
        initial_seed
            .as_ref()
            .map(|s| s.3.clone())
            .unwrap_or_default()
    });
    let mut range_min = use_signal(|| {
        initial_seed
            .as_ref()
            .map(|s| s.4.clone())
            .unwrap_or_default()
    });
    let mut range_max = use_signal(|| {
        initial_seed
            .as_ref()
            .map(|s| s.5.clone())
            .unwrap_or_default()
    });
    let mut sats_amount = use_signal(|| {
        initial_seed
            .as_ref()
            .map(|s| s.6.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "0".to_string())
    });
    let mut use_fixed_sats = use_signal(|| {
        initial_seed
            .as_ref()
            .is_some_and(|s| s.6.trim().parse::<i64>().unwrap_or(0) > 0)
    });
    let mut premium = use_signal(|| {
        initial_seed
            .as_ref()
            .map(|s| s.7.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "0".to_string())
    });
    let mut payment_method = use_signal(|| {
        initial_seed
            .as_ref()
            .map(|s| s.8.clone())
            .unwrap_or_default()
    });
    let mut buyer_invoice = use_signal(String::new);
    let mut cashu_mint_url = use_signal(|| {
        mostro::try_get_node_config()
            .and_then(|c| c.all_cashu_mint_urls().into_iter().next())
            .unwrap_or_default()
    });
    let mut expiration = use_signal(|| {
        initial_seed
            .as_ref()
            .map(|s| s.9)
            .unwrap_or(ExpirationPreset::OneDay)
    });
    let mut draft_restored = use_signal(|| initial_seed.as_ref().is_some_and(|s| s.10));
    let mut mobile_preview_open = use_signal(|| false);
    let mut submitting = use_signal(|| false);
    let mut error = use_signal(|| Option::<String>::None);
    let mut xsl_rate_input = use_signal(String::new);
    let mut show_discover_modal = use_signal(|| false);
    let nav = navigator();

    use_mostro_back_dismiss(
        *show_discover_modal.read(),
        use_callback(move |()| show_discover_modal.set(false)),
    );

    let content_hash = use_memo(move || {
        let kind_str = match *order_kind.read() {
            OrderKind::Buy => "buy",
            OrderKind::Sell => "sell",
        };
        let range_str = if *is_range.read() { "range" } else { "fixed" };
        let exp_str = expiration.read().as_tag();
        calculate_multi_hash(&[
            kind_str,
            &fiat_code.read(),
            range_str,
            &fiat_amount.read(),
            &range_min.read(),
            &range_max.read(),
            &sats_amount.read(),
            &premium.read(),
            &payment_method.read(),
            &buyer_invoice.read(),
            exp_str,
        ])
    });
    let unsaved = use_unsaved_changes(content_hash);

    // Autosave non-sensitive order draft to `LocalDraftStore` (excludes `buyer_invoice`).
    use_effect(move || {
        let _hash = *content_hash.read();
        if !*unsaved.is_dirty.read() {
            return;
        }
        let Some(pk) = auth_store::get_pubkey().filter(|p| !p.is_empty()) else {
            return;
        };
        let draft = MostroOrderDraft {
            order_kind: *order_kind.peek(),
            fiat_code: fiat_code.peek().clone(),
            is_range: *is_range.peek(),
            fiat_amount: fiat_amount.peek().clone(),
            range_min: range_min.peek().clone(),
            range_max: range_max.peek().clone(),
            sats_amount: sats_amount.peek().clone(),
            premium: premium.peek().clone(),
            payment_method: payment_method.peek().clone(),
            expiration: *expiration.peek(),
            saved_at: crate::platform::timestamp::now_secs(),
        };
        MOSTRO_ORDER_DRAFTS.save(&[&pk], &draft);
        draft_restored.set(false);
    });

    use_future(move || async move {
        if yadio::rates_are_stale() {
            let _ = yadio::fetch_yadio_rates().await;
        }
    });

    let suggestions: Vec<String> = {
        use crate::services::btc_price::RateTableStoreExt;
        let query = fiat_code.read().trim().to_uppercase();
        let prices_store = btc_price::BTC_PRICES.resolve().data();
        let prices = prices_store.read();
        let yadio_store = yadio::YADIO_RATES.resolve().data();
        let yadio = yadio_store.read();
        let mut set = std::collections::BTreeSet::new();
        for cur in DIRECTORY_CURRENCIES {
            set.insert((*cur).to_string());
        }
        for k in prices.keys() {
            set.insert(k.clone());
        }
        for k in yadio.keys() {
            set.insert(k.clone());
        }
        let mut list: Vec<String> = if query.is_empty() {
            set.into_iter().collect()
        } else {
            set.into_iter().filter(|k| k.starts_with(&query)).collect()
        };
        if let Some(pos) = list.iter().position(|c| c == "XSL") {
            let xsl = list.remove(pos);
            list.insert(0, xsl);
        }
        list
    };

    let fc_upper_live = fiat_code.read().trim().to_uppercase();
    let is_xsl_order = nostrblue_mostro::scruple::is_scruple_currency(&fc_upper_live);
    let xsl_requires_fixed_sats = is_xsl_order && btc_price::get_btc_price("XSL").is_none();
    let sats_val: i64 = sats_amount.read().trim().parse().unwrap_or(0);
    let prem_val: i64 = premium.read().trim().parse().unwrap_or(0);
    let is_fixed_pricing = *use_fixed_sats.read() || xsl_requires_fixed_sats;
    let is_buy = *order_kind.read() == OrderKind::Buy;

    // Force Fixed Amount whenever Full Privacy Mode is active (prevents range drafts
    // or toggled privacy mode from leaving `is_range = true` stuck on the form, `H17`).
    use_effect(move || {
        if *mostro::MOSTRO_PRIVACY_MODE.read() && *is_range.peek() {
            is_range.set(false);
        }
    });

    // When switching to `XSL` on a daemon without an `XSL` market feed, enforce
    // Fixed Sats mode (`premium = 0`, non-range) and prefill Scruple L1 payment method.
    use_effect(use_reactive!(|xsl_requires_fixed_sats| {
        if xsl_requires_fixed_sats {
            if !*use_fixed_sats.peek() {
                use_fixed_sats.set(true);
            }
            if *is_range.peek() {
                is_range.set(false);
            }
            if prem_val != 0 {
                premium.set("0".to_string());
            }
            if payment_method.peek().trim().is_empty() {
                payment_method.set("Scruple L1 (On-Chain)".to_string());
            }
        }
    }));

    let node_cfg = mostro::MOSTRO_NODE_CONFIG.read().clone();
    let is_cashu_daemon = node_cfg.as_ref().is_some_and(|n| n.is_cashu_escrow());
    let daemon_cashu_mints: Vec<String> = node_cfg
        .as_ref()
        .map(|n| n.all_cashu_mint_urls())
        .unwrap_or_default();
    // Reactively sync `cashu_mint_url` whenever the active daemon or its advertised
    // Cashu mint allowlist changes (`H17`).
    {
        let mints_key = daemon_cashu_mints.clone();
        use_effect(use_reactive!(|mints_key| {
            if !mints_key.is_empty() {
                let current = cashu_mint_url.peek().trim().to_string();
                let current_canon =
                    nostrblue_protocol::cashu_types::canonicalize_escrow_mint_url(&current).ok();
                if current_canon.as_ref().is_none_or(|c| {
                    !mints_key.iter().any(|m| {
                        nostrblue_protocol::cashu_types::canonicalize_escrow_mint_url(m)
                            .ok()
                            .as_deref()
                            == Some(c.as_str())
                    })
                }) {
                    cashu_mint_url.set(mints_key[0].clone());
                }
            }
        }));
    }
    let in_maintenance = node_cfg.as_ref().is_some_and(|n| n.maintenance_mode);
    let accepted_currencies: Vec<String> = node_cfg
        .as_ref()
        .map(|n| n.fiat_currencies_accepted.clone())
        .unwrap_or_default();
    let default_exp_hours = node_cfg.as_ref().and_then(|n| n.expiration_hours);

    // Live quote, fee & bond calculator using Mostro's canonical formula.
    let fc_upper = fiat_code.read().trim().to_uppercase();
    let spot_btc_price = btc_price::get_btc_price(&fc_upper);
    let prem_factor = 1.0 - prem_val as f64 / 100.0;
    let eff_btc_price = spot_btc_price
        .filter(|&p| p > 0.0 && prem_factor > 0.0)
        .map(|p| p / prem_factor);
    let est_sats_pair: Option<(u64, Option<u64>)> = if sats_val > 0 {
        Some((sats_val as u64, None))
    } else if let Some(spot) = spot_btc_price.filter(|&p| p > 0.0) {
        if *is_range.read() {
            let min_f: f64 = range_min.read().trim().parse().unwrap_or(0.0);
            let max_f: f64 = range_max.read().trim().parse().unwrap_or(0.0);
            if let (Some(min_sats), Some(max_sats)) = (
                nostrblue_mostro::sats_from_fiat_with_premium(min_f, spot, prem_val as f64),
                nostrblue_mostro::sats_from_fiat_with_premium(max_f, spot, prem_val as f64),
            ) {
                Some((min_sats, Some(max_sats)))
            } else {
                None
            }
        } else {
            let fa: f64 = fiat_amount.read().trim().parse().unwrap_or(0.0);
            nostrblue_mostro::sats_from_fiat_with_premium(fa, spot, prem_val as f64)
                .map(|s| (s, None))
        }
    } else {
        None
    };

    let gross_sats_for_buyer = est_sats_pair.map(|(a, _)| a);
    let node_fee_rate = node_cfg.as_ref().and_then(|n| n.fee);
    // Pass NET buyer sats (gross - split fee) to ReceiveInvoicePicker so 1-click NWC/Cashu
    // invoices match Mostro's `amount - fee` payout validation!
    let net_buyer_sats = gross_sats_for_buyer
        .filter(|&s| s > 0)
        .map(|gross| mostro::flow::expected_buyer_net_sats(gross, node_fee_rate));

    let ref_sats_for_limits = est_sats_pair.map(|(a, b)| b.unwrap_or(a)).unwrap_or(0);
    let est_split_fee_sats = node_fee_rate.and_then(|fee| {
        if ref_sats_for_limits > 0 {
            Some(((ref_sats_for_limits as f64) * fee / 2.0).round() as u64)
        } else {
            None
        }
    });
    // Daemon-exact maker bond notional (`mostro/src/util.rs::maker_bond_notional_sats`):
    // - Range order: `max_fiat` at spot with `premium = 0`
    // - Fixed-price non-range (`sats_val > 0`): `sats_val` directly (never live spot)
    // - Market-priced single: `fiat_amount` at spot with `premium = 0`
    let range_mode = *is_range.read();
    let maker_bond_notional = nostrblue_mostro::resolve_mostro_bond_notional_sats(
        nostrblue_mostro::BondNotionalInput {
            is_maker: true,
            is_range: range_mode,
            fixed_price_sats: if !range_mode && sats_val > 0 {
                Some(sats_val as u64)
            } else {
                None
            },
            sats_amount: if !range_mode && sats_val > 0 {
                Some(sats_val as u64)
            } else {
                None
            },
            fiat_amount: fiat_amount
                .read()
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|&v| v.is_finite() && v > 0.0),
            max_fiat: range_max
                .read()
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|&v| v.is_finite() && v > 0.0),
            premium: prem_val as f64,
            spot_btc_price,
        },
    )
    .unwrap_or(0);
    let est_bond_sats = node_cfg.as_ref().and_then(|n| {
        if !n.bond_enabled {
            return None;
        }
        let applies_to_maker = n
            .bond_apply_to
            .as_deref()
            .map(|a| {
                let lower = a.trim().to_ascii_lowercase();
                lower.is_empty() || lower == "make" || lower == "both" || lower == "all"
            })
            .unwrap_or(true);
        if !applies_to_maker {
            return None;
        }
        Some(nostrblue_mostro::compute_mostro_bond_amount(
            maker_bond_notional,
            n.bond_amount_pct,
            n.bond_base_amount_sats,
        ))
    });
    let sats_limit_warning: Option<String> = node_cfg.as_ref().and_then(|n| {
        let (min_check, max_check) = match est_sats_pair {
            Some((min_s, Some(max_s))) => (min_s, max_s),
            Some((s, None)) => (s, s),
            None => return None,
        };
        if min_check == 0 && max_check == 0 {
            return None;
        }
        if let Some(min_s) = n.min_order_amount
            && min_check < min_s
        {
            return Some(format!(
                "Below daemon minimum ({} sats; minimum side is ~{} sats).",
                format_sats_with_separator(min_s),
                format_sats_with_separator(min_check),
            ));
        }
        if let Some(max_s) = n.max_order_amount
            && max_check > max_s
        {
            return Some(format!(
                "Above daemon maximum ({} sats; maximum side is ~{} sats).",
                format_sats_with_separator(max_s),
                format_sats_with_separator(max_check),
            ));
        }
        None
    });
    let currency_warning: Option<String> = if !accepted_currencies.is_empty()
        && !fc_upper.is_empty()
        && !accepted_currencies
            .iter()
            .any(|c| c.eq_ignore_ascii_case(&fc_upper))
    {
        Some(format!(
            "This daemon accepts: {}",
            accepted_currencies.join(", ")
        ))
    } else {
        None
    };

    // Live Cashu mint spendable balance check when creating a Sell BTC order on a Cashu daemon.
    #[cfg(feature = "cashu")]
    let cashu_mint_balance: Option<u64> = if is_cashu_daemon {
        let mint = cashu_mint_url.read().trim().to_string();
        if !mint.is_empty() {
            Some(
                nostrblue_core::lifecycle::mostro_host_port()
                    .map(|p| p.cashu_mint_spendable_balance(&mint))
                    .unwrap_or(0),
            )
        } else {
            None
        }
    } else {
        None
    };
    #[cfg(not(feature = "cashu"))]
    let cashu_mint_balance: Option<u64> = None;
    let cashu_balance_shortfall: Option<(u64, u64)> = if is_cashu_daemon && !is_buy {
        match (cashu_mint_balance, ref_sats_for_limits) {
            (Some(bal), req) if req > 0 && bal < req => Some((bal, req)),
            _ => None,
        }
    } else {
        None
    };

    let can_submit_form = key_ui_state == CreateOrderKeyUiState::Ready
        && terms_accepted != Some(false)
        && !*submitting.read()
        && !in_maintenance
        && !mostro::is_restore_in_progress()
        && !fc_upper.is_empty()
        && !payment_method.read().trim().is_empty()
        && if *is_range.read() {
            !range_min.read().trim().is_empty() && !range_max.read().trim().is_empty()
        } else {
            !fiat_amount.read().trim().is_empty()
        };

    let on_submit_order = use_callback(move |()| {
        if *submitting.peek() {
            return;
        }
        if mostro::is_restore_in_progress() {
            error.set(Some(
                "Session restore in progress — please wait a few seconds before publishing."
                    .to_string(),
            ));
            return;
        }
        error.set(None);
        let fc = fiat_code.peek().trim().to_uppercase();
        let pm = payment_method.peek().trim().to_string();
        if fc.is_empty() {
            error.set(Some("Currency is required.".to_string()));
            return;
        }
        let sats_raw = sats_amount.peek().trim().to_string();
        let sats: i64 = if sats_raw.is_empty() {
            0
        } else {
            match sats_raw.parse::<i64>() {
                Ok(v) => v,
                Err(_) => {
                    error.set(Some(
                        "Sats amount must be a whole integer without commas or decimals (0 for market rate)."
                            .to_string(),
                    ));
                    return;
                }
            }
        };
        let prem_raw = premium.peek().trim().to_string();
        let prem: i64 = if prem_raw.is_empty() {
            0
        } else {
            match prem_raw.parse::<i64>() {
                Ok(v) => v,
                Err(_) => {
                    error.set(Some(
                        "Premium must be a whole integer percentage (e.g. -2, 0, 3).".to_string(),
                    ));
                    return;
                }
            }
        };
        if sats < 0 {
            error.set(Some("Sats amount cannot be negative.".to_string()));
            return;
        }
        if *use_fixed_sats.peek() && sats == 0 {
            error.set(Some(
                "Fixed-sats pricing requires a positive sats amount (> 0).".to_string(),
            ));
            return;
        }
        if !(-99..=99).contains(&prem) {
            error.set(Some("Premium must be between -99% and +99%.".to_string()));
            return;
        }
        if sats > 0 && prem != 0 {
            error.set(Some(
                "Cannot combine a fixed sats amount with a premium. Set one to 0.".to_string(),
            ));
            return;
        }

        let node_cfg_pre = mostro::try_get_node_config();
        let daemon_accepted_list = node_cfg_pre
            .as_ref()
            .map(|c| c.fiat_currencies_accepted.clone())
            .unwrap_or_default();
        if !daemon_accepted_list.is_empty()
            && !daemon_accepted_list
                .iter()
                .any(|c| c.eq_ignore_ascii_case(&fc))
        {
            error.set(Some(format!(
                "Currency {fc} is not in this daemon's accepted list ({}). Switch daemons or pick a supported currency.",
                daemon_accepted_list.join(", ")
            )));
            return;
        }
        let is_xsl = nostrblue_mostro::scruple::is_scruple_currency(&fc);
        let has_market_quote =
            btc_price::get_btc_price(&fc).is_some() || yadio::is_currency_supported(&fc);
        let yadio_has_rates = {
            use crate::services::btc_price::RateTableStoreExt;
            !yadio::YADIO_RATES.resolve().data().peek().is_empty()
        };
        if sats == 0
            && ((is_xsl && btc_price::get_btc_price("XSL").is_none())
                || (!has_market_quote && yadio_has_rates))
        {
            error.set(Some(format!(
                "No market price feed available for {fc}. Enter a fixed sats amount (> 0) instead."
            )));
            return;
        }
        if pm.is_empty() {
            error.set(Some("Payment method is required.".to_string()));
            return;
        }

        let (fiat_amt, min_amt, max_amt) = if *is_range.peek() {
            if *mostro::MOSTRO_PRIVACY_MODE.peek() {
                error.set(Some(
                    "Range orders cannot be created while Full Privacy Mode is enabled. Switch to Fixed Amount or disable Privacy Mode in /settings/mostro.".to_string(),
                ));
                return;
            }
            let min: i64 = match range_min.peek().trim().parse::<i64>() {
                Ok(v) => v,
                Err(_) => {
                    error.set(Some("Range minimum must be a whole integer.".to_string()));
                    return;
                }
            };
            let max: i64 = match range_max.peek().trim().parse::<i64>() {
                Ok(v) => v,
                Err(_) => {
                    error.set(Some("Range maximum must be a whole integer.".to_string()));
                    return;
                }
            };
            if min <= 0 || max <= 0 {
                error.set(Some("Range min and max must be positive.".to_string()));
                return;
            }
            if min >= max {
                error.set(Some("Range min must be less than max.".to_string()));
                return;
            }
            if sats != 0 {
                error.set(Some(
                    "Range orders must use market pricing (sats = 0).".to_string(),
                ));
                return;
            }
            (0, Some(min), Some(max))
        } else {
            let fa: i64 = match fiat_amount.peek().trim().parse::<i64>() {
                Ok(v) => v,
                Err(_) => {
                    error.set(Some(
                        if fc == "XSL" {
                            "XSL amount must be a whole integer (Mostro requires whole-unit amounts; 1 XSL = 100,000,000 grains)."
                        } else {
                            "Fiat amount must be a whole integer without decimals or commas."
                        }
                        .to_string(),
                    ));
                    return;
                }
            };
            if fa <= 0 {
                error.set(Some("Amount must be positive.".to_string()));
                return;
            }
            (fa, None, None)
        };

        let inv = mostro::flow::normalize_payment_request(&buyer_invoice.peek());
        let node_cfg_snapshot = mostro::try_get_node_config();
        let is_cashu_d = node_cfg_snapshot.as_ref().is_some_and(|n| n.is_cashu_escrow());
        let buyer_inv = if is_buy && !is_cashu_d && !inv.is_empty() {
            let (nets, fee, exp_win, min_sats) = node_cfg_snapshot
                .as_ref()
                .map(|n| {
                    (
                        n.lnd_networks.clone(),
                        n.fee,
                        n.invoice_expiration_window,
                        n.min_order_amount,
                    )
                })
                .unwrap_or_default();
            let expected_gross = (sats > 0).then_some(sats as u64);
            let now_secs = crate::platform::timestamp::now_secs();
            if let Err(e) = mostro::flow::validate_invoice_for_node_full(
                &inv,
                expected_gross,
                fee,
                &nets,
                exp_win,
                min_sats,
                now_secs,
            ) {
                error.set(Some(format!("Invalid payout invoice: {e}")));
                return;
            }
            Some(inv)
        } else {
            None
        };
        let chosen_cashu_mint = if is_cashu_d {
            let trimmed = cashu_mint_url.peek().trim().to_string();
            if trimmed.is_empty() {
                error.set(Some(
                    "Select or enter a Cashu mint URL for this Cashu-escrow daemon.".to_string(),
                ));
                return;
            }
            let canonical_mint = match nostrblue_protocol::cashu_types::canonicalize_escrow_mint_url(&trimmed) {
                Ok(c) => c,
                Err(e) => {
                    error.set(Some(e));
                    return;
                }
            };
            let allowed_mints: Vec<String> = node_cfg_snapshot
                .as_ref()
                .map(|n| n.all_cashu_mint_urls())
                .unwrap_or_default()
                .into_iter()
                .filter_map(|m| nostrblue_protocol::cashu_types::canonicalize_escrow_mint_url(&m).ok())
                .collect();
            if !allowed_mints.is_empty() && !allowed_mints.iter().any(|m| m == &canonical_mint) {
                error.set(Some(
                    "Selected Cashu mint is not in this daemon's accepted mint list.".to_string(),
                ));
                return;
            }
            Some(canonical_mint)
        } else {
            None
        };

        if node_cfg_snapshot.as_ref().is_some_and(|n| n.maintenance_mode) {
            error.set(Some(
                "This daemon is currently in maintenance mode and not accepting new orders."
                    .to_string(),
            ));
            return;
        }

        // Honor the user's chosen `ExpirationPreset` directly (never clamp down to
        // `expiration_hours`, which is only the daemon's default TTL when `expires_at` is omitted).
        let expires_at =
            Some(crate::platform::timestamp::now_secs() as i64 + expiration.read().secs());
        let session_gen = auth_store::session_generation();

        submitting.set(true);
        spawn(async move {
            let node = match mostro::try_get_node_config() {
                Some(n) => n,
                None => {
                    error.set(Some(
                        "Mostro node not configured. Visit /settings/mostro.".to_string(),
                    ));
                    submitting.set(false);
                    return;
                }
            };
            if node.is_legacy_v1() {
                error.set(Some(
                    "This daemon only supports legacy protocol v1 (NIP-59). Switch to a protocol v2 daemon."
                        .to_string(),
                ));
                submitting.set(false);
                return;
            }
            if node.maintenance_mode {
                error.set(Some(
                    "This daemon is currently in maintenance mode and is not accepting new orders."
                        .to_string(),
                ));
                submitting.set(false);
                return;
            }
            let (trade_keys, trade_index_used, is_privacy_trade) =
                match mostro::keys::allocate_next_protocol_trade_keys_with_mode() {
                    Ok(triple) => triple,
                    Err(e) => {
                        error.set(Some(format!("Key derivation failed: {e}")));
                        submitting.set(false);
                        return;
                    }
                };
            let trade_index_opt = Some(trade_index_used);
            let k = match mostro::try_get() {
                Some(k) => k,
                None => {
                    error.set(Some("Mostro keys not initialized.".to_string()));
                    submitting.set(false);
                    return;
                }
            };
            let trade_pubkey_hex = trade_keys.public_key().to_hex();

            let kind = match *order_kind.read() {
                OrderKind::Buy => MostroKind::Buy,
                OrderKind::Sell => MostroKind::Sell,
            };

            let mut order = SmallOrder::new(
                None,
                Some(kind),
                Some(MostroStatus::Pending),
                sats,
                fc.clone(),
                min_amt,
                max_amt,
                fiat_amt,
                pm.clone(),
                prem,
                None,
                None,
                buyer_inv,
                Some(0),
                expires_at,
            );
            order.cashu_mint_url = chosen_cashu_mint.clone();

            // Record passively for 1-click InvalidTradeIndex retry (preserving cashu_mint_url & daemon).
            mostro::pending_retry::record_attempt(
                mostro::pending_retry::PendingRetryIntent::NewOrder {
                    kind: format!("{kind}"),
                    fiat_code: fc.clone(),
                    fiat_amount: fiat_amt,
                    min_amount: min_amt,
                    max_amount: max_amt,
                    sats_amount: sats,
                    premium: prem,
                    payment_method: pm.clone(),
                    buyer_invoice: order.buyer_invoice.clone(),
                    expires_at,
                    cashu_mint_url: order.cashu_mint_url.clone(),
                },
                node.pubkey.clone(),
            );

            let message = mostro::new_order(is_privacy_trade, order.clone(), trade_index_used);
            let sent_request_id = message.get_inner_message_kind().request_id;
            let identity_keys = k
                .signing_identity_keys(&trade_keys, is_privacy_trade)
                .clone();
            drop(k);

            let node_pk = match parse_node_pubkey(&node.pubkey) {
                Ok(p) => p,
                Err(e) => {
                    error.set(Some(e));
                    submitting.set(false);
                    return;
                }
            };

            let fiat_display = if *is_range.read() {
                format!(
                    "{}-{}",
                    range_min.read().trim(),
                    range_max.read().trim()
                )
            } else {
                fiat_amount.read().trim().to_string()
            };
            let placeholder_order_id = if is_privacy_trade {
                format!("maker-priv-{}", sent_request_id.unwrap_or(0))
            } else {
                format!("maker-{trade_index_used}")
            };
            let payment_methods_vec: Vec<String> = pm
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            let mut placeholder_trade = Trade::new_pending(
                placeholder_order_id.clone(),
                String::new(),
                String::new(),
                TradeRole::Maker,
                format!("{kind}"),
                fiat_display.clone(),
                fc.clone(),
                if sats > 0 { Some(sats) } else { None },
                prem as f64,
                payment_methods_vec.clone(),
                trade_index_opt,
            );
            placeholder_trade.my_trade_pubkey = Some(trade_pubkey_hex.clone());
            placeholder_trade.last_request_id = sent_request_id;
            placeholder_trade.privacy_mode = is_privacy_trade;
            placeholder_trade.min_fiat = min_amt.map(|v| v as f64);
            placeholder_trade.max_fiat = max_amt.map(|v| v as f64);
            placeholder_trade.expires_at = expires_at;
            placeholder_trade.daemon_pubkey = node.pubkey.clone();
            placeholder_trade.daemon_relays = node.relays.clone();
            placeholder_trade.cashu_mint_url = chosen_cashu_mint.clone();
            if let Some(ref inv) = order.buyer_invoice
                && !inv.trim().is_empty()
            {
                placeholder_trade.my_payout_invoice = Some(inv.trim().to_string());
            }
            mostro::upsert_trade(placeholder_trade);
            // Pre-send creation ledger append so crash/reload mid-flight still knows we own this order.
            mostro::creation_ledger::append(mostro::creation_ledger::CreationLedgerEntry {
                order_id: placeholder_order_id.clone(),
                role: TradeRole::Maker,
                kind: format!("{kind}"),
                trade_index: trade_index_opt,
                privacy_mode: is_privacy_trade,
                my_trade_pubkey: Some(trade_pubkey_hex.clone()),
                daemon_pubkey: node.pubkey.clone(),
                created_at: crate::platform::timestamp::now_secs() as i64,
                confirmed: false,
            });
            let _ = mostro::publish_trades().await;

            ensure_node_relays_connected().await;
            if auth_store::session_generation() != session_gen {
                submitting.set(false);
                return;
            }

            let client = match crate::stores::nostr_client::get_client() {
                Some(c) => c,
                None => {
                    error.set(Some("Nostr client not available".to_string()));
                    submitting.set(false);
                    return;
                }
            };

            // Step 1: Resolve effective PoW BEFORE opening ReqWatcher.
            let pow = mostro::resolve_effective_pow(&node, node_pk).await;
            if auth_store::session_generation() != session_gen {
                submitting.set(false);
                return;
            }

            // Step 2: Open REQ for daemon reply BEFORE sending.
            let urls: Vec<nostr::types::RelayUrl> = node
                .relays
                .iter()
                .filter_map(|u| nostr::types::RelayUrl::parse(u).ok())
                .collect();
            let sub_filter =
                mostro::client::active_trade_filter_for_daemon(node_pk, &[trade_keys.public_key()]);
            let sub_targets: Vec<(nostr::types::RelayUrl, Vec<Filter>)> = urls
                .iter()
                .map(|url| (url.clone(), vec![sub_filter.clone()]))
                .collect();
            let mut reply_watch = match ReqWatcher::open(
                client.clone(),
                SubTarget::Targeted(sub_targets),
                None,
                "mostro create_order",
            )
            .await
            {
                Ok(watcher) => watcher,
                Err(e) => {
                    mostro::remove_trade(&placeholder_order_id);
                    mostro::creation_ledger::remove_by_order_id(&placeholder_order_id);
                    let _ = mostro::publish_trades().await;
                    error.set(Some(format!("Subscription failed: {e}")));
                    submitting.set(false);
                    return;
                }
            };

            // Step 3: Send the message.
            if let Err(e) = mostro::send_mostro_message(
                &message,
                &identity_keys,
                &trade_keys,
                node_pk,
                &node.relays,
                pow,
            )
            .await
            {
                reply_watch.close().await;
                if auth_store::session_generation() == session_gen {
                    mostro::remove_trade(&placeholder_order_id);
                    mostro::creation_ledger::remove_by_order_id(&placeholder_order_id);
                    let _ = mostro::publish_trades().await;
                }
                error.set(Some(format!("Send failed: {e}")));
                submitting.set(false);
                return;
            }

            // Step 4: Wait up to 15s for the authenticated daemon ACK matching `sent_request_id`.
            let trade_pk_for_filter = trade_keys.public_key();
            let trade_keys_for_unwrap = trade_keys.clone();
            let (ack, ack_end) = reply_watch
                .wait(Duration::from_secs(15), move |event: nostr::event::Event| {
                    let trade_keys = trade_keys_for_unwrap.clone();
                    async move {
                        if event.kind != Kind::GiftWrap
                            && event.kind != Kind::PrivateDirectMessage
                        {
                            return None;
                        }
                        if !event
                            .tags
                            .public_keys()
                            .any(|pk| pk == trade_pk_for_filter)
                        {
                            return None;
                        }
                        let unwrapped = match mostro::client::unwrap_mostro_response_from(
                            &event,
                            &trade_keys,
                            &node_pk,
                        )
                        .await
                        {
                            Ok(Some(u)) => u,
                            _ => return None,
                        };
                        let inner_req_id = unwrapped.message.get_inner_message_kind().request_id;
                        if let (Some(expected), Some(actual)) = (sent_request_id, inner_req_id)
                            && actual != expected
                        {
                            return None;
                        }
                        let action = unwrapped
                            .message
                            .inner_action()
                            .unwrap_or(mostro_core::prelude::Action::CantDo);
                        Some((event.id, action, unwrapped))
                    }
                })
                .await;
            reply_watch.close().await;

            if auth_store::session_generation() != session_gen {
                submitting.set(false);
                return;
            }

            let mut real_order_id: Option<String> = None;
            let mut maker_bond_invoice: Option<String> = None;
            let mut daemon_expires_at: Option<i64> = None;
            let mut daemon_sats: Option<i64> = None;

            match ack {
                Some((ack_event_id, action, unwrapped)) => {
                    mostro::dedup::mark_seen(ack_event_id);
                    match action {
                        mostro_core::prelude::Action::NewOrder => {
                            if let Some(mostro_core::prelude::Payload::Order(ord)) =
                                &unwrapped.message.get_inner_message_kind().payload
                            {
                                if let Some(id) = ord.id {
                                    real_order_id = Some(id.to_string());
                                }
                                if let Some(exp) = ord.expires_at
                                    && exp > 0
                                {
                                    daemon_expires_at = Some(exp);
                                }
                                if ord.amount > 0 {
                                    daemon_sats = Some(ord.amount);
                                }
                            } else if let Some(id) = unwrapped.message.get_inner_message_kind().id {
                                real_order_id = Some(id.to_string());
                            }
                        }
                        mostro_core::prelude::Action::PayBondInvoice => {
                            let inner = unwrapped.message.get_inner_message_kind();
                            if let Some(id) = inner.id {
                                real_order_id = Some(id.to_string());
                            }
                            if let Some(mostro_core::prelude::Payload::PaymentRequest(
                                maybe_ord,
                                bolt11,
                                _,
                            )) = &inner.payload
                            {
                                if real_order_id.is_none()
                                    && let Some(ord) = maybe_ord
                                    && let Some(id) = ord.id
                                {
                                    real_order_id = Some(id.to_string());
                                }
                                maker_bond_invoice = Some(bolt11.clone());
                            }
                        }
                        mostro_core::prelude::Action::CantDo => {
                            let cant_do_reason =
                                match &unwrapped.message.get_inner_message_kind().payload {
                                    Some(mostro_core::prelude::Payload::CantDo(r)) => r.clone(),
                                    _ => None,
                                };
                            let msg = cant_do_reason
                                .as_ref()
                                .map(crate::stores::mostro::cant_do_message)
                                .unwrap_or_else(|| "Order rejected".to_string());
                            if matches!(
                                cant_do_reason,
                                Some(mostro_core::prelude::CantDoReason::InvalidTradeIndex)
                            ) {
                                mostro::pending_retry::stash(
                                    mostro::pending_retry::PendingRetryIntent::NewOrder {
                                        kind: format!("{kind}"),
                                        fiat_code: fc.clone(),
                                        fiat_amount: fiat_amt,
                                        min_amount: min_amt,
                                        max_amount: max_amt,
                                        sats_amount: sats,
                                        premium: prem,
                                        payment_method: pm.clone(),
                                        buyer_invoice: order.buyer_invoice.clone(),
                                        expires_at,
                                        cashu_mint_url: order.cashu_mint_url.clone(),
                                    },
                                    node.pubkey.clone(),
                                );
                                spawn(async move {
                                    let _ = mostro::request_last_trade_index().await;
                                });
                            }
                            mostro::remove_trade(&placeholder_order_id);
                            mostro::creation_ledger::remove_by_order_id(&placeholder_order_id);
                            let _ = mostro::publish_trades().await;
                            error.set(Some(msg));
                            submitting.set(false);
                            return;
                        }
                        _ => {}
                    }
                }
                None if ack_end == WatchEnd::StreamClosed => {
                    log::info!("Mostro listen ended without result");
                }
                None => {
                    log::info!(
                        "Mostro NewOrder ACK timed out after 15s, navigating with placeholder ID"
                    );
                    let sent_pow = pow;
                    let _ = mostro::client::fetch_and_apply_daemon_info(node_pk, &node.relays).await;
                    let actual_pow = mostro::try_get_node_config()
                        .map(|cfg| {
                            cfg.effective_pow_for_action(&mostro_core::prelude::Action::NewOrder)
                        })
                        .unwrap_or(sent_pow);
                    if actual_pow > sent_pow {
                        toast.warning(
                            "Order may have been rejected".to_string(),
                            ToastOptions::new()
                                .description(format!(
                                    "Daemon requires PoW {actual_pow} for new orders but we sent {sent_pow}. \
                                     Node capabilities have been refreshed — please retry."
                                ))
                                .duration(Duration::from_secs(10)),
                        );
                    }
                }
            }

            let order_id_for_nav = real_order_id
                .clone()
                .unwrap_or_else(|| placeholder_order_id.clone());

            // Merge ACK onto the CURRENT live TRADES row (never clobber concurrent
            // status/invoice/counterparty updates applied by `use_mostro_session`!).
            let existing_live = real_order_id
                .as_deref()
                .and_then(mostro::find_by_order_id)
                .or_else(|| mostro::find_by_order_id(&placeholder_order_id));
            let mut trade = existing_live.unwrap_or_else(|| {
                Trade::new_pending(
                    order_id_for_nav.clone(),
                    String::new(),
                    String::new(),
                    TradeRole::Maker,
                    format!("{kind}"),
                    fiat_display.clone(),
                    fc.clone(),
                    if sats > 0 { Some(sats) } else { None },
                    prem as f64,
                    payment_methods_vec.clone(),
                    trade_index_opt,
                )
            });
            trade.order_id = order_id_for_nav.clone();
            if trade.d_tag.is_empty() && real_order_id.is_some() {
                trade.d_tag = order_id_for_nav.clone();
            }
            if trade.my_trade_pubkey.is_none() {
                trade.my_trade_pubkey = Some(trade_pubkey_hex.clone());
            }
            trade.last_request_id = trade.last_request_id.or(sent_request_id);
            trade.privacy_mode = is_privacy_trade;
            trade.min_fiat = trade.min_fiat.or(min_amt.map(|v| v as f64));
            trade.max_fiat = trade.max_fiat.or(max_amt.map(|v| v as f64));
            if let Some(exp) = daemon_expires_at {
                trade.expires_at = Some(exp);
            } else {
                trade.expires_at = trade.expires_at.or(expires_at);
            }
            if let Some(amt) = daemon_sats {
                trade.sats_amount = Some(amt);
            }
            if sats > 0 && min_amt.is_none() {
                trade.fixed_price_sats = Some(sats);
            }
            trade.daemon_fee_rate = trade.daemon_fee_rate.or(node.fee);
            if trade.daemon_pubkey.is_empty() {
                trade.daemon_pubkey = node.pubkey.clone();
            }
            if trade.daemon_relays.is_empty() {
                trade.daemon_relays = node.relays.clone();
            }
            if trade.cashu_mint_url.is_none() {
                trade.cashu_mint_url = chosen_cashu_mint.clone();
            }
            if trade.my_payout_invoice.is_none()
                && let Some(ref inv) = order.buyer_invoice
                && !inv.trim().is_empty()
            {
                trade.my_payout_invoice = Some(inv.trim().to_string());
            }
            if let Some(bolt11) = maker_bond_invoice {
                if trade.status == mostro::TradeStatus::Pending {
                    trade.status = mostro::TradeStatus::WaitingMakerBond;
                }
                if trade.pending_hold_invoice.is_none() {
                    trade.pending_hold_invoice = Some(bolt11);
                }
                trade.is_bond_invoice = Some(true);
            }
            // Remove ghost `maker-{N}` / `maker-priv-*` placeholder before upserting
            // the confirmed real UUID row (`C7`).
            if real_order_id.is_some() && order_id_for_nav != placeholder_order_id {
                mostro::remove_trade(&placeholder_order_id);
                mostro::creation_ledger::remove_by_order_id(&placeholder_order_id);
            }
            mostro::upsert_trade(trade);
            mostro::creation_ledger::append(mostro::creation_ledger::CreationLedgerEntry {
                order_id: order_id_for_nav.clone(),
                role: TradeRole::Maker,
                kind: format!("{kind}"),
                trade_index: trade_index_opt,
                privacy_mode: is_privacy_trade,
                my_trade_pubkey: Some(trade_pubkey_hex),
                daemon_pubkey: node.pubkey.clone(),
                created_at: crate::platform::timestamp::now_secs() as i64,
                confirmed: real_order_id.is_some(),
            });
            let _ = mostro::publish_trades().await;

            // Clear local draft on successful submission.
            if let Some(pk) = auth_store::get_pubkey().filter(|p| !p.is_empty()) {
                MOSTRO_ORDER_DRAFTS.clear(&[&pk]);
            }

            if real_order_id.is_some() {
                toast.info(
                    "Order confirmed".to_string(),
                    ToastOptions::new()
                        .description("The daemon accepted your order.".to_string())
                        .duration(Duration::from_secs(3)),
                );
            } else {
                toast.info(
                    "Order submitted".to_string(),
                    ToastOptions::new()
                        .description("Waiting for daemon confirmation…".to_string())
                        .duration(Duration::from_secs(3)),
                );
            }
            unsaved.mark_saved(*content_hash.peek());
            nav.replace(crate::route_paths::mostro_trade_detail(&(order_id_for_nav)));
            submitting.set(false);
        });
    });

    let suggested_methods = payment_methods_for_currency(&fc_upper);
    let current_pm_text = payment_method.read().clone();
    let active_daemon_name = node_cfg
        .as_ref()
        .map(|cfg| {
            crate::stores::profiles::get_profile_tracked(&cfg.pubkey)
                .and_then(|p| p.display_name.or(p.name))
                .filter(|s| !s.trim().is_empty())
                .or_else(|| mostro::find_by_pubkey(&cfg.pubkey).map(|c| c.region.to_string()))
                .or_else(|| cfg.label.clone().filter(|s| !s.trim().is_empty()))
                .unwrap_or_else(|| crate::utils::format::truncate_pubkey(&cfg.pubkey))
        })
        .unwrap_or_else(|| "Select Daemon".to_string());

    let draft_badge = if *draft_restored.read() {
        Some(ComposerDraftBadge::Saved("Draft restored".to_string()))
    } else if *unsaved.is_dirty.read() {
        Some(ComposerDraftBadge::Saved("Draft saved".to_string()))
    } else {
        None
    };

    let daemon_header_btn = rsx! {
        button {
            r#type: "button",
            class: "inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-full border border-border bg-card hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer max-w-[170px]",
            onclick: move |_| show_discover_modal.set(true),
            span { class: "truncate", "{active_daemon_name}" }
            ChevronDownIcon { class: "w-3.5 h-3.5 text-muted-foreground shrink-0".to_string() }
        }
    };

    let est_sats_summary = match est_sats_pair {
        Some((min_s, Some(max_s))) => format!(
            "{} – {} sats",
            format_sats_with_separator(min_s),
            format_sats_with_separator(max_s),
        ),
        Some((s, None)) => format!("{} sats", format_sats_with_separator(s)),
        None => "Enter amount".to_string(),
    };

    rsx! {
        ComposerShell {
            action_icon: Some(rsx! { crate::components::icons::ArrowsExchangeIcon { class: "w-4 h-4".to_string() } }),
            auth_icon: Some(rsx! { crate::components::icons::ArrowsExchangeIcon { class: "w-7 h-7".to_string() } }),
            action_accent: Some("text-amber-500"),
            title: "Create P2P Order".to_string(),
            subtitle: Some("Mostro · Non-custodial peer-to-peer Bitcoin escrow".to_string()),
            width: ComposerWidth::Studio,
            back_route: Some(crate::route_paths::mostro_home().into()),
            submit_label: "Publish Order".to_string(),
            submitting_label: "Publishing…".to_string(),
            can_submit: can_submit_form,
            is_submitting: *submitting.read(),
            on_submit: Some(on_submit_order),
            header_actions: Some(daemon_header_btn),
            draft_badge,
            error: error.read().clone(),
            on_dismiss_error: move |_| error.set(None),
            has_unsaved_changes: *unsaved.is_dirty.read(),

            if *show_discover_modal.read() {
                DaemonDiscoveryModal {
                    on_close: move |_| show_discover_modal.set(false),
                    on_daemon_selected: move |_| show_discover_modal.set(false),
                }
            }
            if terms_accepted == Some(false) {
                crate::components::TermsAcceptanceModal {
                    terms: crate::components::Terms::MostroTrading,
                    on_accept: move |_| {},
                }
            } else {
                div { class: "space-y-4",
                    if in_maintenance {
                        div { class: "p-3.5 rounded-2xl border border-amber-500/40 bg-amber-500/10 text-amber-800 dark:text-amber-300 text-sm",
                            "This daemon is in maintenance mode — creating new orders is temporarily paused."
                        }
                    }
                    if is_cashu_daemon && node_cfg.as_ref().is_some_and(|n| n.is_cashu_experimental()) {
                        div {
                            role: "alert",
                            class: "p-3.5 rounded-2xl border border-amber-500/40 bg-amber-500/10 text-amber-800 dark:text-amber-300 text-xs leading-relaxed",
                            "Experimental Cashu Escrow (mostrod < 0.21.0): this daemon advertises Cashu escrow, where post-lock daemon actions (FiatSent / Release / Cancel / Dispute) are not active yet. Settlement and refunds rely on client-side 2-of-3 P2PK signatures in E2E chat or seller locktime recovery."
                        }
                    }

                    match key_ui_state {
                        CreateOrderKeyUiState::NotInitialized => rsx! {
                            div { class: "p-5 bg-card border border-amber-500/35 rounded-2xl space-y-3 text-sm",
                                p { class: "font-semibold text-amber-700 dark:text-amber-300",
                                    "Funding Key Required for Mostro P2P Trading"
                                }
                                p { class: "text-xs text-muted-foreground leading-relaxed",
                                    "Your Mostro trade keys are deterministically derived from your 24-word Funding Key (m/44'/1237'/38383'/0/0). Set up or import your Funding Key to publish P2P orders."
                                }
                                div { class: "flex flex-wrap items-center gap-2",
                                    button {
                                        r#type: "button",
                                        class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 transition cursor-pointer",
                                        onclick: move |_| {
                                            if let Some(port) = nostrblue_core::lifecycle::mostro_host_port() {
                                                port.open_funds_key_modal();
                                            }
                                            mostro::keys::init();
                                        },
                                        "Set Up Funding Key"
                                    }
                                    button {
                                        r#type: "button",
                                        class: "px-3 py-2 rounded-xl border border-border text-xs font-medium hover:bg-accent transition cursor-pointer",
                                        onclick: move |_| mostro::keys::init(),
                                        "Retry Key Init"
                                    }
                                }
                            }
                        },
                        CreateOrderKeyUiState::Loading => rsx! {
                            div { class: "p-5 bg-card border border-border rounded-2xl text-sm text-muted-foreground",
                                "Loading Mostro keys…"
                            }
                        },
                        CreateOrderKeyUiState::Error(ref e) => rsx! {
                            div { class: "p-5 bg-card border border-destructive/40 rounded-2xl text-sm text-destructive",
                                "Error: {e}"
                            }
                        },
                        CreateOrderKeyUiState::Ready => rsx! {
                            // Collapsible Mobile Live Preview Bar (<1024px)
                            div { class: "lg:hidden rounded-2xl border border-border bg-card overflow-hidden",
                                button {
                                    r#type: "button",
                                    class: "w-full px-4 py-3 flex items-center justify-between gap-2 text-xs cursor-pointer hover:bg-accent/40 transition",
                                    onclick: move |_| mobile_preview_open.toggle(),
                                    div { class: "flex items-center gap-2 min-w-0",
                                        span {
                                            class: if is_buy {
                                                "px-2 py-0.5 rounded-md font-bold bg-emerald-500/15 text-emerald-700 dark:text-emerald-300"
                                            } else {
                                                "px-2 py-0.5 rounded-md font-bold bg-amber-500/15 text-amber-700 dark:text-amber-300"
                                            },
                                            if is_buy { "BUY BTC" } else { "SELL BTC" }
                                        }
                                        span { class: "font-semibold font-mono tabular-nums text-foreground truncate",
                                            "{est_sats_summary}"
                                        }
                                    }
                                    div { class: "flex items-center gap-1.5 text-muted-foreground shrink-0",
                                        span { "Preview" }
                                        ChevronDownIcon {
                                            class: if *mobile_preview_open.read() {
                                                "w-4 h-4 rotate-180 transition-transform".to_string()
                                            } else {
                                                "w-4 h-4 transition-transform".to_string()
                                            },
                                        }
                                    }
                                }
                                if *mobile_preview_open.read() {
                                    div { class: "px-4 pb-3.5 pt-2 border-t border-border/60 space-y-1.5 text-xs tabular-nums",
                                        div { class: "flex justify-between",
                                            span { class: "text-muted-foreground", "Taker sees" }
                                            span { class: "font-medium",
                                                if is_buy { "SELL BTC to you" } else { "BUY BTC from you" }
                                            }
                                        }
                                        if let Some(fee_sats) = est_split_fee_sats {
                                            div { class: "flex justify-between",
                                                span { class: "text-muted-foreground", "Your half of fee" }
                                                span { "~{format_sats_with_separator(fee_sats)} sats" }
                                            }
                                        }
                                        if let Some(bond_sats) = est_bond_sats {
                                            div { class: "flex justify-between",
                                                span { class: "text-muted-foreground", "Est. anti-abuse bond" }
                                                span { class: "text-amber-700 dark:text-amber-300 font-medium",
                                                    "~{format_sats_with_separator(bond_sats)} sats"
                                                }
                                            }
                                        }
                                        if let Some(ref warn) = sats_limit_warning {
                                            div { class: "mt-2 p-2 rounded-xl border border-amber-500/40 bg-amber-500/10 text-amber-800 dark:text-amber-300",
                                                "{warn}"
                                            }
                                        }
                                    }
                                }
                            }
                            if let Some(ref warn) = sats_limit_warning {
                                div { class: "lg:hidden p-2.5 rounded-xl border border-amber-500/40 bg-amber-500/10 text-xs text-amber-800 dark:text-amber-300",
                                    "{warn}"
                                }
                            }

                            div { class: "grid grid-cols-1 lg:grid-cols-12 gap-5 items-start",
                                // Left: Order Studio Form
                                div { class: "lg:col-span-8",
                                    ComposerCard {
                                        title: Some("Order Parameters".to_string()),
                                        description: Some(
                                            if is_buy {
                                                "As Maker, you pay fiat (or XSL) and receive BTC from escrow once a taker locks funds.".to_string()
                                            } else {
                                                "As Maker, you lock BTC in escrow and receive fiat (or XSL) from the taker.".to_string()
                                            }
                                        ),

                                        // Polarity Toggle: Buy Bitcoin (Emerald) / Sell Bitcoin (Amber) — zero red!
                                        div { class: "grid grid-cols-2 gap-2 p-1 rounded-xl bg-muted/60 border border-border/70",
                                            button {
                                                r#type: "button",
                                                class: if *order_kind.read() == OrderKind::Buy {
                                                    "py-2.5 text-sm font-semibold rounded-lg bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 border border-emerald-500/40 cursor-pointer"
                                                } else {
                                                    "py-2.5 text-sm font-medium rounded-lg text-muted-foreground hover:text-foreground transition cursor-pointer"
                                                },
                                                onclick: move |_| order_kind.set(OrderKind::Buy),
                                                "Buy Bitcoin"
                                            }
                                            button {
                                                r#type: "button",
                                                class: if *order_kind.read() == OrderKind::Sell {
                                                    "py-2.5 text-sm font-semibold rounded-lg bg-amber-500/15 text-amber-700 dark:text-amber-300 border border-amber-500/40 cursor-pointer"
                                                } else {
                                                    "py-2.5 text-sm font-medium rounded-lg text-muted-foreground hover:text-foreground transition cursor-pointer"
                                                },
                                                onclick: move |_| order_kind.set(OrderKind::Sell),
                                                "Sell Bitcoin"
                                            }
                                        }

                                        // Currency Field with 29-currency + XSL quick chips & autocomplete (no maxlength=3)
                                        ComposerField {
                                            label: "Currency".to_string(),
                                            required: true,
                                            div { class: "relative space-y-2",
                                                div { class: "flex flex-wrap items-center gap-1.5",
                                                    button {
                                                        r#type: "button",
                                                        class: if is_xsl_order {
                                                            "inline-flex items-center gap-1 px-2.5 py-1 text-xs font-semibold rounded-full bg-teal-600 text-white cursor-pointer"
                                                        } else {
                                                            "inline-flex items-center gap-1 px-2.5 py-1 text-xs font-semibold rounded-full border border-teal-500/40 text-teal-700 dark:text-teal-300 hover:bg-teal-500/10 transition cursor-pointer"
                                                        },
                                                        onclick: move |_| {
                                                            fiat_code.set("XSL".to_string());
                                                            is_range.set(false);
                                                            premium.set("0".to_string());
                                                            if payment_method.peek().trim().is_empty() {
                                                                payment_method.set("Scruple L1 (On-Chain)".to_string());
                                                            }
                                                            show_suggestions.set(false);
                                                        },
                                                        ScrupleIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                                        span { "Trade XSL / BTC" }
                                                    }
                                                    for curr in accepted_currencies.iter().take(10) {
                                                        {
                                                            let c = curr.clone();
                                                            let active = fc_upper.eq_ignore_ascii_case(&c);
                                                            rsx! {
                                                                button {
                                                                    key: "acc-{c}",
                                                                    r#type: "button",
                                                                    class: if active {
                                                                        "px-2.5 py-1 text-xs font-mono font-semibold rounded-full bg-primary text-primary-foreground cursor-pointer"
                                                                    } else {
                                                                        "px-2.5 py-1 text-xs font-mono rounded-full bg-muted hover:bg-accent text-foreground transition cursor-pointer"
                                                                    },
                                                                    onclick: move |_| {
                                                                        fiat_code.set(c.clone());
                                                                        show_suggestions.set(false);
                                                                    },
                                                                    "{curr}"
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                                input {
                                                    class: "w-full p-2.5 border border-border rounded-xl bg-background text-sm font-mono uppercase focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                                    r#type: "text",
                                                    placeholder: "USD, EUR, BRL, CRC, PHP, XSL…",
                                                    value: "{fiat_code}",
                                                    oninput: move |e| {
                                                        fiat_code.set(e.value().to_uppercase());
                                                        show_suggestions.set(true);
                                                    },
                                                    onfocus: move |_| show_suggestions.set(true),
                                                }
                                                if let Some(ref warn) = currency_warning {
                                                    div { class: "p-2.5 rounded-xl border border-amber-500/40 bg-amber-500/10 text-xs text-amber-800 dark:text-amber-300 flex items-center justify-between gap-2 flex-wrap",
                                                        span { "{warn}" }
                                                        button {
                                                            r#type: "button",
                                                            class: "underline font-semibold shrink-0 cursor-pointer",
                                                            onclick: move |_| show_discover_modal.set(true),
                                                            "Switch Daemon"
                                                        }
                                                    }
                                                }
                                                if *show_suggestions.read() && !suggestions.is_empty() {
                                                    PopoverBackdrop {
                                                        on_close: move |_| show_suggestions.set(false),
                                                    }
                                                    div { class: "absolute z-30 w-full mt-1 bg-card border border-border rounded-xl shadow-lg max-h-48 overflow-y-auto scrollbar-styled",
                                                        for sug in &suggestions {
                                                            {
                                                                let s_click = sug.clone();
                                                                rsx! {
                                                                    button {
                                                                        key: "sug-{sug}",
                                                                        r#type: "button",
                                                                        class: "w-full text-left px-3 py-2 text-sm hover:bg-accent focus:bg-accent font-mono cursor-pointer",
                                                                        onclick: move |_| {
                                                                            fiat_code.set(s_click.clone());
                                                                            show_suggestions.set(false);
                                                                        },
                                                                        "{sug}"
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }

                                        // Order Structure: Fixed vs Range (ComposerSegmentedControl)
                                        ComposerField {
                                            label: "Amount Structure".to_string(),
                                            helper: if xsl_requires_fixed_sats {
                                                Some("XSL uses fixed-sats pricing (whole-unit XSL >= 1; 1 XSL = 100,000,000 grains) so it works on any unmodified Mostro daemon.".to_string())
                                            } else if *mostro::MOSTRO_PRIVACY_MODE.read() {
                                                Some("Range orders require rotating trade keys; disable Full Privacy mode in /settings/mostro to enable range orders.".to_string())
                                            } else {
                                                None
                                            },
                                            ComposerSegmentedControl {
                                                options: vec![
                                                    SegmentedOption::new("fixed", "Fixed Amount"),
                                                    SegmentedOption::new("range", "Range (Min – Max)"),
                                                ],
                                                value: if *is_range.read() { "range".to_string() } else { "fixed".to_string() },
                                                disabled: *mostro::MOSTRO_PRIVACY_MODE.read() || xsl_requires_fixed_sats,
                                                compact: true,
                                                on_change: move |val: String| {
                                                    let next_range = val == "range";
                                                    is_range.set(next_range);
                                                    if next_range {
                                                        use_fixed_sats.set(false);
                                                        sats_amount.set("0".to_string());
                                                        buyer_invoice.set(String::new());
                                                    }
                                                },
                                            }
                                        }

                                        // Amount Inputs
                                        if *is_range.read() {
                                            div { class: "grid grid-cols-2 gap-3",
                                                ComposerField {
                                                    label: format!("Min Amount ({fc_upper})"),
                                                    required: true,
                                                    input {
                                                        class: "w-full p-2.5 border border-border rounded-xl bg-background text-sm font-mono tabular-nums",
                                                        r#type: "number",
                                                        placeholder: "50",
                                                        value: "{range_min}",
                                                        oninput: move |e| range_min.set(e.value()),
                                                    }
                                                }
                                                ComposerField {
                                                    label: format!("Max Amount ({fc_upper})"),
                                                    required: true,
                                                    input {
                                                        class: "w-full p-2.5 border border-border rounded-xl bg-background text-sm font-mono tabular-nums",
                                                        r#type: "number",
                                                        placeholder: "500",
                                                        value: "{range_max}",
                                                        oninput: move |e| range_max.set(e.value()),
                                                    }
                                                }
                                            }
                                        } else {
                                            ComposerField {
                                                label: format!("Amount ({fc_upper})"),
                                                required: true,
                                                input {
                                                    class: "w-full p-2.5 border border-border rounded-xl bg-background text-sm font-mono tabular-nums",
                                                    r#type: "number",
                                                    placeholder: "100",
                                                    value: "{fiat_amount}",
                                                    oninput: move |e| {
                                                        let raw = e.value();
                                                        fiat_amount.set(raw.clone());
                                                        if is_xsl_order
                                                            && let (Ok(rate), Ok(qty)) = (
                                                                xsl_rate_input.peek().trim().parse::<f64>(),
                                                                raw.trim().parse::<u64>(),
                                                            )
                                                            && let Some(total) = nostrblue_mostro::scruple::total_sats_from_rate(qty, rate)
                                                        {
                                                            sats_amount.set(total.to_string());
                                                        }
                                                    },
                                                }
                                            }
                                        }

                                        // Two-way XSL / BTC Rate Calculator
                                        if is_xsl_order {
                                            {
                                                let xsl_qty: u64 = fiat_amount.read().trim().parse::<u64>().unwrap_or(0);
                                                let total_sats_u64: u64 = sats_val.max(0) as u64;
                                                let implied_xsl_btc = nostrblue_mostro::scruple::xsl_per_btc(total_sats_u64, xsl_qty);
                                                let implied_usd_xsl = btc_price::get_btc_price("USD").and_then(|btc_usd| {
                                                    nostrblue_mostro::scruple::usd_per_xsl(total_sats_u64, xsl_qty, btc_usd)
                                                });
                                                rsx! {
                                                    div { class: "p-3.5 rounded-xl border border-teal-500/35 bg-teal-500/5 space-y-2 text-xs",
                                                        div { class: "flex items-center justify-between gap-2 flex-wrap",
                                                            span { class: "inline-flex items-center gap-1.5 font-semibold text-teal-700 dark:text-teal-300",
                                                                ScrupleIcon { class: "w-4 h-4 shrink-0".to_string() }
                                                                "XSL / BTC Rate Calculator"
                                                            }
                                                            if let Some(usd) = implied_usd_xsl {
                                                                span { class: "text-muted-foreground tabular-nums",
                                                                    "Implied: ~${usd:.4} / XSL"
                                                                }
                                                            }
                                                        }
                                                        div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2.5",
                                                            div {
                                                                label { class: "text-[11px] text-muted-foreground", "Rate (sats per 1 XSL)" }
                                                                input {
                                                                    class: "w-full mt-1 p-2 border border-border rounded-xl bg-background text-sm font-mono tabular-nums",
                                                                    r#type: "number",
                                                                    placeholder: "e.g. 50000",
                                                                    value: "{xsl_rate_input}",
                                                                    oninput: move |e| {
                                                                        let raw = e.value();
                                                                        xsl_rate_input.set(raw.clone());
                                                                        if let (Ok(rate), Ok(qty)) = (
                                                                            raw.trim().parse::<f64>(),
                                                                            fiat_amount.read().trim().parse::<u64>(),
                                                                        ) && let Some(total) = nostrblue_mostro::scruple::total_sats_from_rate(qty, rate)
                                                                        {
                                                                            sats_amount.set(total.to_string());
                                                                        }
                                                                    },
                                                                }
                                                            }
                                                            div { class: "flex flex-col justify-end pb-1 text-[11px] text-muted-foreground tabular-nums space-y-0.5",
                                                                if let Some(xpb) = implied_xsl_btc {
                                                                    span { "Implied: {xpb:.2} XSL / BTC" }
                                                                }
                                                                if xsl_qty > 0 {
                                                                    span { "Exact: {xsl_qty.saturating_mul(nostrblue_mostro::scruple::GRAINS_PER_XSL)} grains" }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }

                                        // Pricing Mode: Market Rate + Premium vs Fixed Sats
                                        ComposerField {
                                            label: "Pricing Mode".to_string(),
                                            div { class: "space-y-3",
                                                ComposerSegmentedControl {
                                                    options: vec![
                                                        SegmentedOption::new("market", "Market Rate + Premium %"),
                                                        SegmentedOption::new("fixed", "Fixed Sats"),
                                                    ],
                                                    value: if is_fixed_pricing { "fixed".to_string() } else { "market".to_string() },
                                                    disabled: *is_range.read() || xsl_requires_fixed_sats,
                                                    compact: true,
                                                    on_change: move |mode: String| {
                                                        if mode == "fixed" {
                                                            use_fixed_sats.set(true);
                                                            premium.set("0".to_string());
                                                            if sats_amount.peek().trim().parse::<i64>().unwrap_or(0) <= 0 {
                                                                let suggested = est_sats_pair.map(|(s, _)| s).unwrap_or(50_000);
                                                                sats_amount.set(suggested.to_string());
                                                            }
                                                        } else {
                                                            use_fixed_sats.set(false);
                                                            sats_amount.set("0".to_string());
                                                        }
                                                    },
                                                }

                                                if is_fixed_pricing {
                                                    input {
                                                        class: "w-full p-2.5 border border-border rounded-xl bg-background text-sm font-mono tabular-nums",
                                                        r#type: "number",
                                                        placeholder: "Total sats (e.g. 100000)",
                                                        value: "{sats_amount}",
                                                        oninput: move |e| {
                                                            let raw = e.value();
                                                            sats_amount.set(raw.clone());
                                                            if is_xsl_order
                                                                && let (Ok(total), Ok(qty)) = (
                                                                    raw.trim().parse::<u64>(),
                                                                    fiat_amount.read().trim().parse::<u64>(),
                                                                )
                                                                && let Some(rate) = nostrblue_mostro::scruple::sats_per_xsl(total, qty)
                                                            {
                                                                xsl_rate_input.set(format!("{}", rate.round() as u64));
                                                            }
                                                        },
                                                    }
                                                } else {
                                                    div { class: "space-y-1.5",
                                                        div { class: "flex items-center gap-1.5 flex-wrap",
                                                            for preset in [-2i64, 0, 1, 2, 3, 5] {
                                                                {
                                                                    let active = prem_val == preset;
                                                                    let label = if preset > 0 { format!("+{preset}%") } else { format!("{preset}%") };
                                                                    rsx! {
                                                                        button {
                                                                            key: "prem-{preset}",
                                                                            r#type: "button",
                                                                            class: if active {
                                                                                "px-2.5 py-1 rounded-full text-xs font-semibold bg-primary text-primary-foreground cursor-pointer"
                                                                            } else {
                                                                                "px-2.5 py-1 rounded-full text-xs font-medium bg-muted hover:bg-accent text-foreground cursor-pointer"
                                                                            },
                                                                            onclick: move |_| premium.set(preset.to_string()),
                                                                            "{label}"
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                        input {
                                                            class: "w-full p-2.5 border border-border rounded-xl bg-background text-sm font-mono tabular-nums",
                                                            r#type: "number",
                                                            placeholder: "0 (whole % between -99 and +99)",
                                                            value: "{premium}",
                                                            oninput: move |e| premium.set(e.value()),
                                                        }
                                                    }
                                                }
                                            }
                                        }

                                        // Currency-aware Payment Method Chips + Free-form Input
                                        ComposerField {
                                            label: "Payment Method(s)".to_string(),
                                            required: true,
                                            div { class: "space-y-2",
                                                div { class: "flex flex-wrap gap-1.5",
                                                    for method in suggested_methods.iter() {
                                                        {
                                                            let m = (*method).to_string();
                                                            let selected = current_pm_text
                                                                .split(',')
                                                                .any(|part| part.trim().eq_ignore_ascii_case(&m));
                                                            rsx! {
                                                                button {
                                                                    key: "pm-{m}",
                                                                    r#type: "button",
                                                                    class: if selected {
                                                                        "px-2.5 py-1 text-xs font-semibold rounded-full bg-primary text-primary-foreground cursor-pointer"
                                                                    } else {
                                                                        "px-2.5 py-1 text-xs font-medium rounded-full bg-muted hover:bg-accent text-foreground transition cursor-pointer"
                                                                    },
                                                                    onclick: move |_| {
                                                                        let next = toggle_payment_method_csv(
                                                                            &payment_method.read(),
                                                                            &m,
                                                                        );
                                                                        payment_method.set(next);
                                                                    },
                                                                    "{method}"
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                                input {
                                                    class: "w-full p-2.5 border border-border rounded-xl bg-background text-sm",
                                                    r#type: "text",
                                                    placeholder: "Select chips above or type custom method(s)",
                                                    value: "{payment_method}",
                                                    oninput: move |e| payment_method.set(e.value()),
                                                }
                                            }
                                        }

                                        // Cashu Escrow Mint selector + live balance check (Cashu-mode daemons only)
                                        if is_cashu_daemon {
                                            div { class: "p-3.5 rounded-xl border border-purple-500/30 bg-purple-500/5 space-y-2.5",
                                                div { class: "flex items-center justify-between gap-2 flex-wrap",
                                                    label { class: "inline-flex items-center gap-1.5 text-xs font-semibold text-purple-700 dark:text-purple-300",
                                                        ShieldIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                                        "Cashu 2-of-3 Escrow Mint"
                                                    }
                                                    if let Some(bal) = cashu_mint_balance {
                                                        span { class: "inline-flex items-center gap-1 text-[11px] font-mono tabular-nums text-muted-foreground",
                                                            WalletIcon { class: "w-3.5 h-3.5 text-purple-500".to_string() }
                                                            "Spendable: {format_sats_with_separator(bal)} sats"
                                                        }
                                                    }
                                                }
                                                if !daemon_cashu_mints.is_empty() {
                                                    div { class: "flex flex-wrap gap-1.5",
                                                        for mint in daemon_cashu_mints.iter() {
                                                            {
                                                                let m = mint.clone();
                                                                let active = cashu_mint_url.read().trim().eq_ignore_ascii_case(&m);
                                                                rsx! {
                                                                    button {
                                                                        key: "cm-{m}",
                                                                        r#type: "button",
                                                                        class: if active {
                                                                            "px-2.5 py-1 text-xs font-mono rounded-lg bg-purple-600 text-white cursor-pointer"
                                                                        } else {
                                                                            "px-2.5 py-1 text-xs font-mono rounded-lg bg-muted hover:bg-accent text-foreground transition cursor-pointer"
                                                                        },
                                                                        onclick: move |_| cashu_mint_url.set(m.clone()),
                                                                        "{mint}"
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                } else {
                                                    input {
                                                        class: "w-full p-2.5 border border-border rounded-xl bg-background text-xs font-mono",
                                                        r#type: "url",
                                                        placeholder: "https://mint.minibits.cash/Bitcoin",
                                                        value: "{cashu_mint_url}",
                                                        oninput: move |e| cashu_mint_url.set(e.value()),
                                                    }
                                                    p { class: "text-[11px] text-muted-foreground",
                                                        "This daemon allows any NUT-07/11/12 Cashu mint with an active sat keyset."
                                                    }
                                                }
                                                if let Some((bal, req)) = cashu_balance_shortfall {
                                                    div { class: "p-2.5 rounded-xl border border-amber-500/35 bg-amber-500/10 text-xs text-amber-800 dark:text-amber-300 flex items-center justify-between gap-2 flex-wrap",
                                                        div { class: "flex items-center gap-1.5",
                                                            AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                                                            span {
                                                                "Spendable mint balance ({format_sats_with_separator(bal)} sats) is below the ~{format_sats_with_separator(req)} sats escrow lock."
                                                            }
                                                        }
                                                        {
                                                            #[cfg(feature = "cashu")]
                                                            {
                                                                rsx! {
                                                                    Link {
                                                                        to: crate::route_paths::cashu_wallet(),
                                                                        class: "underline font-semibold shrink-0",
                                                                        "Top up Cashu Wallet"
                                                                    }
                                                                }
                                                            }
                                                            #[cfg(not(feature = "cashu"))]
                                                            {
                                                                rsx! {}
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }

                                        // Buyer Payout Invoice (passes NET buyer sats, fixing gross-sats mismatch!)
                                        if is_buy && !is_cashu_daemon && !*is_range.read() {
                                            ReceiveInvoicePicker {
                                                value: buyer_invoice,
                                                expected_sats: net_buyer_sats,
                                                is_fixed_sats: is_fixed_pricing && sats_val > 0,
                                                auto_prefill_lud16: true,
                                                label: i18n::tr("mostro.payout_invoice_optional"),
                                                helper_text: Some(
                                                    if is_fixed_pricing && sats_val > 0 {
                                                        "Optional: supply a Lightning Address or net-amount invoice now, or add one after a seller takes your order.".to_string()
                                                    } else {
                                                        "For market-priced orders, use a Lightning Address here or wait until take-time to generate an exact BOLT-11 invoice.".to_string()
                                                    }
                                                ),
                                                disabled: *submitting.read(),
                                            }
                                        }

                                        // Order Expiration Presets (never clamped to daemon's default `expiration_hours`)
                                        ComposerField {
                                            label: "Order Book Expiration".to_string(),
                                            counter: default_exp_hours.map(|h| format!("Daemon default: {h}h")),
                                            div { class: "flex flex-wrap gap-1.5",
                                                for (preset, label) in ExpirationPreset::ALL.iter().copied() {
                                                    {
                                                        let active = *expiration.read() == preset;
                                                        rsx! {
                                                            button {
                                                                key: "exp-{label}",
                                                                r#type: "button",
                                                                class: if active {
                                                                    "px-3 py-1.5 text-xs font-semibold rounded-xl bg-primary text-primary-foreground cursor-pointer"
                                                                } else {
                                                                    "px-3 py-1.5 text-xs font-medium rounded-xl border border-border text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer"
                                                                },
                                                                onclick: move |_| expiration.set(preset),
                                                                "{label}"
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }

                                // Right: Sticky Desktop Live Quote, Fee & Bond Preview
                                div { class: "hidden lg:block lg:col-span-4 lg:sticky lg:top-20",
                                    ComposerCard {
                                        title: Some("Live Order Preview".to_string()),
                                        description: Some(format!("Daemon: {active_daemon_name}")),
                                        div { class: "space-y-2 text-xs tabular-nums",
                                            div { class: "flex justify-between",
                                                span { class: "text-muted-foreground", "Your Side (Maker)" }
                                                span {
                                                    class: if is_buy {
                                                        "font-semibold text-emerald-700 dark:text-emerald-300"
                                                    } else {
                                                        "font-semibold text-amber-700 dark:text-amber-300"
                                                    },
                                                    if is_buy { "Buy BTC" } else { "Sell BTC" }
                                                }
                                            }
                                            div { class: "flex justify-between",
                                                span { class: "text-muted-foreground", "Order Book Badge" }
                                                span { class: "font-medium text-foreground",
                                                    if is_buy { "SELL BTC (to you)" } else { "BUY BTC (from you)" }
                                                }
                                            }
                                            if let Some(spot) = spot_btc_price {
                                                div { class: "flex justify-between",
                                                    span { class: "text-muted-foreground", "Spot BTC/{fc_upper}" }
                                                    span { class: "font-medium",
                                                        "{format_sats_with_separator(spot.round() as u64)} {fc_upper}"
                                                    }
                                                }
                                            }
                                            if let Some(eff) = eff_btc_price {
                                                if prem_val != 0 {
                                                    div { class: "flex justify-between",
                                                        span { class: "text-muted-foreground", "Effective ({prem_val:+}%)" }
                                                        span { class: "font-medium",
                                                            "{format_sats_with_separator(eff.round() as u64)} {fc_upper}"
                                                        }
                                                    }
                                                }
                                            }
                                            div { class: "flex justify-between pt-2 border-t border-border/60",
                                                span { class: "text-muted-foreground", "Estimated Sats" }
                                                span { class: "font-semibold text-foreground", "{est_sats_summary}" }
                                            }
                                            if let Some(fee_sats) = est_split_fee_sats {
                                                div { class: "flex justify-between",
                                                    span { class: "text-muted-foreground", "Your half of fee" }
                                                    span { "~{format_sats_with_separator(fee_sats)} sats" }
                                                }
                                            }
                                            if is_buy {
                                                if let Some(net) = net_buyer_sats {
                                                    div { class: "flex justify-between",
                                                        span { class: "text-muted-foreground", "Net payout you receive" }
                                                        span { class: "font-semibold text-emerald-700 dark:text-emerald-300",
                                                            "~{format_sats_with_separator(net)} sats"
                                                        }
                                                    }
                                                }
                                            }
                                            if let Some(bond_sats) = est_bond_sats {
                                                div { class: "flex justify-between",
                                                    span { class: "text-muted-foreground", "Est. anti-abuse bond" }
                                                    span { class: "text-amber-700 dark:text-amber-300 font-medium",
                                                        "~{format_sats_with_separator(bond_sats)} sats"
                                                    }
                                                }
                                            }
                                            if let Some(ref cfg) = node_cfg {
                                                if let (Some(min_s), Some(max_s)) = (cfg.min_order_amount, cfg.max_order_amount) {
                                                    div { class: "flex justify-between pt-2 border-t border-border/60 text-muted-foreground",
                                                        span { "Daemon limits" }
                                                        span {
                                                            "{format_sats_with_separator(min_s)} – {format_sats_with_separator(max_s)} sats"
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                        if let Some(ref warn) = sats_limit_warning {
                                            div { class: "p-2.5 rounded-xl border border-amber-500/40 bg-amber-500/10 text-xs text-amber-800 dark:text-amber-300",
                                                "{warn}"
                                            }
                                        }
                                    }
                                }
                            }
                        },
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
    fn expiration_presets_cover_short_default_and_multi_day_windows_unclamped() {
        assert_eq!(ExpirationPreset::OneHour.hours(), 1);
        assert_eq!(ExpirationPreset::SixHours.hours(), 6);
        assert_eq!(ExpirationPreset::OneDay.hours(), 24);
        assert_eq!(ExpirationPreset::ThreeDays.hours(), 72);
        assert_eq!(ExpirationPreset::SevenDays.hours(), 168);
        assert_eq!(ExpirationPreset::SevenDays.secs(), 7 * 24 * 3600);
        assert_eq!(ExpirationPreset::ALL.len(), 5);
    }
}
