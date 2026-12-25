//! Create a new Mostro P2P order
//!
//! Full compose form: the user fills in order details, the client builds a
//! `SmallOrder`, wraps it in `Action::NewOrder`, and sends it to the daemon.
//! The daemon assigns an order ID, publishes the kind-38383 event to relays,
//! and ACKs back with `Action::NewOrder` containing the assigned ID.

use crate::components::composer::{ComposerCard, ComposerShell, ComposerWidth};
use crate::components::icons::{ChevronDownIcon, ShieldIcon};
use crate::components::mostro::ReceiveInvoicePicker;
use crate::components::{DaemonDiscoveryModal, PopoverBackdrop};
use crate::hooks::{calculate_multi_hash, use_unsaved_changes};
use crate::routes::Route;
use crate::services::{btc_price, payments::yadio};
use crate::stores::create_menu_store::CreateAction;
use crate::stores::subscription_manager::{ReqWatcher, SubTarget, WatchEnd};
use crate::stores::mostro::nip78 as mostro_terms;
use crate::stores::mostro::trade_store::{Trade, TradeRole};
use crate::stores::mostro::{
    self, MostroKeyState, MOSTRO_KEYS, ensure_node_relays_connected,
    parse_node_pubkey, unwrap_mostro_response,
};
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use mostro_core::order::{Kind as MostroKind, SmallOrder, Status as MostroStatus};
use nostr::prelude::*;
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Debug)]
enum OrderKind {
    Buy,
    Sell,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum ExpirationPreset {
    OneDay,
    ThreeDays,
    SevenDays,
}

impl ExpirationPreset {
    fn hours(self) -> u64 {
        match self {
            Self::OneDay => 24,
            Self::ThreeDays => 72,
            Self::SevenDays => 168,
        }
    }

    fn secs(self) -> i64 {
        (self.hours() * 3600) as i64
    }
}

/// Currency-aware payment method quick-pick chips (synced with community directory).
fn payment_methods_for_currency(currency: &str) -> &'static [&'static str] {
    match currency {
        "ARS" => &["Mercado Pago", "MODO", "CVU", "CBU", "Lemon", "Efectivo"],
        "AUD" => &["PayID", "Revolut", "Alipay", "Cash deposit", "Cash"],
        "BOB" => &["QR", "Transferencia Bancaria", "Efectivo"],
        "BRL" => &["PIX", "TED", "PicPay", "Depósito", "Cash"],
        "CAD" => &["Interac e-Transfer", "Wise", "Revolut", "Bank Transfer", "Cash"],
        "CHF" => &["TWINT", "Bank Transfer", "Cash"],
        "CLP" => &["MACH", "Cuenta RUT", "Mercado Pago", "Transferencia bancaria", "Efectivo"],
        "COP" => &["Nequi", "Daviplata", "PSE", "Llaves BRE-B", "Transferencia bancaria", "Efectivo"],
        "CUP" => &["Transfermovil", "EnZona", "Tarjeta Clásica", "MiTransfer", "Efectivo"],
        "EUR" => &["SEPA instant", "Revolut", "Wise", "Bizum", "Satispay", "Bank Transfer", "Cash"],
        "GBP" => &["Bank Transfer", "Revolut", "Monzo", "Wise", "Cash"],
        "JPY" => &["PayPay", "Bank Transfer", "Cash"],
        "KES" => &["M-PESA", "Equity Bank", "Airtel Money", "Cash"],
        "MXN" => &["SPEI", "CoDi", "Retiro Cajero BBVA", "Efectivo"],
        "NGN" => &["OPay", "PalmPay", "Moniepoint", "Bank Transfer", "Cash"],
        "PEN" => &["Yape", "Plin", "Transferencia bancaria", "Cash"],
        "PYG" => &["SIPAP", "Transferencia bancaria", "Efectivo"],
        "USD" => &["Zelle", "Strike", "Wise", "Revolut", "Cash App", "Venmo", "PayPal", "Cash"],
        "VES" => &["Pago Móvil", "Binance P2P", "Transferencia bancaria", "Efectivo"],
        "XSL" => nostrblue_mostro::scruple::SCRUPLE_PAYMENT_METHODS,
        "ZAR" => &["Capitec", "FNB", "Standard Bank", "FNB eWallet", "Cash"],
        _ => &["Bank Transfer", "Revolut", "Wise", "Cash in person"],
    }
}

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
pub fn MostroCreateOrder() -> Element {
    let key_ui_state = match &*MOSTRO_KEYS.read() {
        MostroKeyState::NotInitialized => CreateOrderKeyUiState::NotInitialized,
        MostroKeyState::Loading => CreateOrderKeyUiState::Loading,
        MostroKeyState::Error(e) => CreateOrderKeyUiState::Error(e.clone()),
        MostroKeyState::Ready(_) => CreateOrderKeyUiState::Ready,
    };
    let terms_accepted = *mostro_terms::P2P_TERMS_ACCEPTED.read();

    let mut order_kind = use_signal(|| OrderKind::Sell);
    // Phase 7.2: default to user's preferred fiat currency (was hardcoded USD).
    let mut fiat_code = use_signal(|| {
        crate::stores::ui::p2p_settings::default_fiat_or_usd()
    });
    let mut show_suggestions = use_signal(|| false);    let mut is_range = use_signal(|| false);
    let mut fiat_amount = use_signal(String::new);
    let mut range_min = use_signal(String::new);
    let mut range_max = use_signal(String::new);
    let mut sats_amount = use_signal(|| "0".to_string());
    let mut premium = use_signal(|| "0".to_string());
    let mut payment_method = use_signal(String::new);
    let mut buyer_invoice = use_signal(String::new);
    let mut cashu_mint_url = use_signal(|| {
        mostro::try_get_node_config()
            .and_then(|c| c.all_cashu_mint_urls().into_iter().next())
            .unwrap_or_default()
    });
    let mut expiration = use_signal(|| ExpirationPreset::ThreeDays);
    let mut submitting = use_signal(|| false);
    let mut error = use_signal(|| Option::<String>::None);
    let mut xsl_rate_input = use_signal(String::new);
    let mut show_discover_modal = use_signal(|| false);
    let nav = navigator();
    let content_hash = use_memo(move || {
        let kind_str = match *order_kind.read() {
            OrderKind::Buy => "buy",
            OrderKind::Sell => "sell",
        };
        let range_str = if *is_range.read() { "range" } else { "fixed" };
        let exp_str = match *expiration.read() {
            ExpirationPreset::OneDay => "1d",
            ExpirationPreset::ThreeDays => "3d",
            ExpirationPreset::SevenDays => "7d",
        };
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

    use_future(move || async move {
        if yadio::rates_are_stale() {
            let _ = yadio::fetch_yadio_rates().await;
        }
    });

    let suggestions: Vec<String> = {
        use crate::services::btc_price::RateTableStoreExt;
        let query = fiat_code.read().to_uppercase();
        let prices_store = btc_price::BTC_PRICES.resolve().data();
        let prices = prices_store.read();
        let yadio_store = yadio::YADIO_RATES.resolve().data();
        let yadio = yadio_store.read();
        let mut set = std::collections::BTreeSet::new();
        set.insert("XSL".to_string());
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
        // Pin XSL near the top when matching so Scruple traders find it effortlessly.
        if let Some(pos) = list.iter().position(|c| c == "XSL") {
            let xsl = list.remove(pos);
            list.insert(0, xsl);
        }
        list
    };

    let fc_upper_live = fiat_code.read().trim().to_uppercase();
    let is_xsl_order = nostrblue_mostro::scruple::is_scruple_currency(&fc_upper_live);
    let xsl_requires_fixed_sats = is_xsl_order && btc_price::get_btc_price("XSL").is_none();
    let sats_val: i64 = sats_amount.read().parse().unwrap_or(0);
    let prem_val: i64 = premium.read().parse().unwrap_or(0);
    let sats_locked = (prem_val != 0 || *is_range.read()) && !xsl_requires_fixed_sats;
    let prem_locked = sats_val != 0 || xsl_requires_fixed_sats;
    let is_buy = *order_kind.read() == OrderKind::Buy;

    // When switching to `XSL` on a daemon without an `XSL` market feed, enforce
    // Fixed Sats mode (`premium = 0`, non-range) and prefill Scruple L1 payment method.
    use_effect(use_reactive!(|xsl_requires_fixed_sats| {
        if xsl_requires_fixed_sats {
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

    // Auto-clamp the default expiration preset if the active daemon advertises
    // a tighter `expiration_hours` window (e.g. 24h vs default 72h).
    use_effect(move || {
        let max_h = mostro::MOSTRO_NODE_CONFIG
            .read()
            .as_ref()
            .and_then(|n| n.expiration_hours)
            .filter(|&h| h > 0);
        if let Some(max_h) = max_h {
            let cur = *expiration.peek();
            if cur.hours() > max_h {
                let clamped = if max_h >= ExpirationPreset::ThreeDays.hours() {
                    ExpirationPreset::ThreeDays
                } else {
                    ExpirationPreset::OneDay
                };
                if cur != clamped {
                    expiration.set(clamped);
                }
            }
        }
    });

    let on_submit = move |_| {
        error.set(None);
        let fc = fiat_code.read().trim().to_uppercase();
        let pm = payment_method.read().trim().to_string();
        if fc.is_empty() {
            error.set(Some("Fiat currency is required.".to_string()));
            return;
        }
        let sats_raw = sats_amount.read().trim().to_string();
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
        let prem_raw = premium.read().trim().to_string();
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

        // Fixed-price orders (`sats > 0`) bypass Mostro's price API completely, so
        // any daemon-accepted currency (including `XSL` / Scruple) is valid without Yadio!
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
        let has_market_quote = btc_price::get_btc_price(&fc).is_some()
            || yadio::is_currency_supported(&fc);
        let yadio_has_rates = {
            use crate::services::btc_price::RateTableStoreExt;
            !yadio::YADIO_RATES.resolve().data().read().is_empty()
        };
        if sats == 0 && !has_market_quote && yadio_has_rates {
            error.set(Some(format!(
                "No market price feed available for {fc}. Enter a fixed sats amount (> 0) instead."
            )));
            return;
        }
        if pm.is_empty() {
            error.set(Some("Payment method is required.".to_string()));
            return;
        }

        let (fiat_amt, min_amt, max_amt) = if *is_range.read() {
            let min: i64 = match range_min.read().trim().parse::<i64>() {
                Ok(v) => v,
                Err(_) => {
                    error.set(Some("Range minimum must be a whole integer.".to_string()));
                    return;
                }
            };
            let max: i64 = match range_max.read().trim().parse::<i64>() {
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
            let fa: i64 = match fiat_amount.read().trim().parse::<i64>() {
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

        let inv = buyer_invoice.read().trim().to_string();
        let node_cfg_snapshot = mostro::try_get_node_config();
        let is_cashu_daemon = node_cfg_snapshot.as_ref().is_some_and(|n| n.is_cashu_escrow());
        let buyer_inv = if is_buy && !is_cashu_daemon && !inv.is_empty() {
            if let Err(e) = mostro::validate_invoice(&inv) {
                error.set(Some(format!("Invalid payout invoice: {e}")));
                return;
            }
            Some(inv)
        } else {
            None
        };
        let chosen_cashu_mint = if is_cashu_daemon {
            let trimmed = cashu_mint_url.read().trim().to_string();
            if trimmed.is_empty() {
                error.set(Some(
                    "Select or enter a Cashu mint URL for this Cashu-escrow daemon.".to_string(),
                ));
                return;
            }
            if !trimmed.starts_with("https://")
                && !trimmed.starts_with("http://localhost")
                && !trimmed.starts_with("http://127.0.0.1")
            {
                error.set(Some("Cashu mint URL must use https://.".to_string()));
                return;
            }
            Some(trimmed)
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
        let max_exp_secs = node_cfg_snapshot
            .as_ref()
            .and_then(|n| n.expiration_hours)
            .filter(|&h| h > 0)
            .map(|h| (h * 3600) as i64);
        let chosen_secs = expiration.read().secs();
        let capped_secs = max_exp_secs.map(|m| chosen_secs.min(m)).unwrap_or(chosen_secs);
        let expires_at = Some(crate::platform::timestamp::now_secs() as i64 + capped_secs);

        submitting.set(true);
        spawn(async move {
            let node = match mostro::try_get_node_config() {
                Some(n) => n,
                None => {
                    error.set(Some(
                        "Mostro node not configured. Visit Settings → P2P.".to_string(),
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

            // Fix B: Build and upsert the placeholder trade BEFORE sending the
            // message. This puts the trade pubkey into TRADES so the always-
            // mounted `use_mostro_session` hook's reactive subscription
            // includes it during the ACK wait — providing a fallback listener
            // even if this function's own `listen_fut` fails (e.g., broadcast
            // channel Lagged during feed backfill). The `upsert` function's
            // placeholder→UUID migration (trade_index / my_trade_pubkey match)
            // ensures a single record when the ACK later updates the order_id.
            let fiat_display = if *is_range.read() {
                format!(
                    "{}-{}",
                    range_min.read().clone(),
                    range_max.read().clone()
                )
            } else {
                fiat_amount.read().clone()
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
            placeholder_trade.cashu_mint_url = chosen_cashu_mint.clone();
            mostro::upsert_trade(placeholder_trade);
            let _ = mostro::publish_trades().await;

            ensure_node_relays_connected().await;

            let client = match crate::stores::nostr_client::get_client() {
                Some(c) => c,
                None => {
                    error.set(Some("Nostr client not available".to_string()));
                    submitting.set(false);
                    return;
                }
            };

            // Step 1: Open the REQ for the daemon's reply. Its listener is
            // attached before the REQ goes out, so nothing is missed (the
            // mostro-cli ordering). It covers Mostro DMs for the trade pubkey
            // and auto-closes after 1 event. Transport-aware: v1 daemons →
            // kind 1059, v2 daemons → kind 14 with `authors=[daemon]` pin.
            // Targeted at the daemon's relays, so we listen where the daemon
            // publishes.
            let urls: Vec<nostr::types::RelayUrl> = node
                .relays
                .iter()
                .filter_map(|u| nostr::types::RelayUrl::parse(u).ok())
                .collect();
            let sub_filter = mostro::active_trade_filter(&[trade_keys.public_key()]);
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
                    let _ = mostro::publish_trades().await;
                    error.set(Some(format!("Subscription failed: {e}")));
                    submitting.set(false);
                    return;
                }
            };

            // Step 2: Resolve the effective PoW (proactively fetches from
            // daemon if our cached value is 0), then send the message.
            let pow = mostro::resolve_effective_pow(&node, node_pk).await;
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
                mostro::remove_trade(&placeholder_order_id);
                let _ = mostro::publish_trades().await;
                error.set(Some(format!("Send failed: {e}")));
                submitting.set(false);
                return;
            }

            // Step 3: Wait up to 15 seconds for the daemon's NewOrder ACK.
            let trade_pk_for_filter = trade_keys.public_key();
            let trade_keys_for_unwrap = trade_keys.clone();
            let (ack, ack_end) = reply_watch
                .wait(Duration::from_secs(15), move |event: nostr::event::Event| {
                    let trade_keys = trade_keys_for_unwrap.clone();
                    async move {
                        // Phase 2d: accept both Mostro DM transports. v1
                        // daemons reply with kind 1059; v2 daemons reply
                        // with kind 14 (authored by the daemon). Other
                        // kinds (e.g. NIP-17 peer chat on kind 14 from a
                        // non-daemon author) are skipped here — the
                        // `unwrap_mostro_response` path below also guards.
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
                        let unwrapped =
                            match unwrap_mostro_response(&event, &trade_keys).await {
                                Ok(Some(u)) => u,
                                _ => return None,
                            };
                        let action = unwrapped
                            .message
                            .inner_action()
                            .unwrap_or(mostro_core::prelude::Action::CantDo);
                        Some((action, unwrapped))
                    }
                })
                .await;
            // The REQ is closed here whatever happened.
            reply_watch.close().await;

            let mut real_order_id: Option<String> = None;
            let mut maker_bond_invoice: Option<String> = None;

            match ack {
                Some((action, unwrapped)) => match action {
                    mostro_core::prelude::Action::NewOrder => {
                        if let Some(mostro_core::prelude::Payload::Order(ord)) =
                            &unwrapped.message.get_inner_message_kind().payload
                            && let Some(id) = ord.id
                        {
                            real_order_id = Some(id.to_string());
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
                        let cant_do_reason = match &unwrapped.message.get_inner_message_kind().payload {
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
                                },
                                node.pubkey.clone(),
                            );
                            spawn(async move {
                                let _ = mostro::request_last_trade_index().await;
                            });
                        }
                        // Remove the pre-send placeholder trade since the
                        // daemon rejected the order.
                        mostro::remove_trade(&placeholder_order_id);
                        let _ = mostro::publish_trades().await;
                        let toast = consume_toast();
                        toast.error(
                            "Cannot proceed".to_string(),
                            ToastOptions::new()
                                .description(msg)
                                .duration(Duration::from_secs(5)),
                        );
                        submitting.set(false);
                        return;
                    }
                    _ => {}
                },
                None if ack_end == WatchEnd::StreamClosed => {
                    log::info!("Mostro listen ended without result");
                }
                None => {
                    log::info!(
                        "Mostro NewOrder ACK timed out after 15s, navigating with placeholder ID"
                    );

                // PoW mismatch detection: the daemon silently discards
                // messages with insufficient proof-of-work (including
                // `pow_first_contact` for NewOrder). Re-fetch full kind-38385
                // capabilities and compare against the effective NewOrder lane.
                let sent_pow = pow;
                let _ = mostro::client::fetch_and_apply_daemon_info(node_pk, &node.relays).await;
                let actual_pow = mostro::try_get_node_config()
                    .map(|cfg| cfg.effective_pow_for_action(&mostro_core::prelude::Action::NewOrder))
                    .unwrap_or(sent_pow);
                if actual_pow > sent_pow {
                    log::warn!(
                        "PoW mismatch: daemon requires {actual_pow} (first-contact/base), we sent {sent_pow}"
                    );
                    let toast = consume_toast();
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

            // Upsert the trade with the real order_id (if ACK'd) or keep the
            // placeholder, preserving WaitingMakerBond + bond invoice when the
            // daemon requires an upfront maker bond.
            let mut trade = Trade::new_pending(
                order_id_for_nav.clone(),
                String::new(),
                String::new(),
                TradeRole::Maker,
                format!("{kind}"),
                fiat_display,
                fc.clone(),
                if sats > 0 { Some(sats) } else { None },
                prem as f64,
                payment_methods_vec,
                trade_index_opt,
            );
            trade.my_trade_pubkey = Some(trade_pubkey_hex.clone());
            trade.last_request_id = sent_request_id;
            trade.privacy_mode = is_privacy_trade;
            trade.min_fiat = min_amt.map(|v| v as f64);
            trade.max_fiat = max_amt.map(|v| v as f64);
            trade.expires_at = expires_at;
            trade.daemon_pubkey = node.pubkey.clone();
            trade.cashu_mint_url = chosen_cashu_mint.clone();
            if let Some(ref inv) = order.buyer_invoice
                && !inv.trim().is_empty()
            {
                trade.my_payout_invoice = Some(inv.trim().to_string());
            }
            if let Some(bolt11) = maker_bond_invoice {
                trade.status = crate::stores::mostro::TradeStatus::WaitingMakerBond;
                trade.pending_hold_invoice = Some(bolt11);
                trade.is_bond_invoice = Some(true);
            }
            mostro::upsert_trade(trade);
            // Record in the durable creation ledger so this order is
            // recoverable even if the rich TRADES cache is later wiped.
            mostro::creation_ledger::append(mostro::creation_ledger::CreationLedgerEntry {
                order_id: order_id_for_nav.clone(),
                role: crate::stores::mostro::TradeRole::Maker,
                kind: format!("{kind}"),
                trade_index: trade_index_opt,
                privacy_mode: is_privacy_trade,
                my_trade_pubkey: Some(trade_pubkey_hex),
                daemon_pubkey: mostro::try_get_node_config()
                    .map(|c| c.pubkey)
                    .unwrap_or_default(),
                created_at: crate::platform::timestamp::now_secs() as i64,
                confirmed: real_order_id.is_some(),
            });
            let _ = mostro::publish_trades().await;

            if real_order_id.is_some() {
                let toast = consume_toast();
                toast.info(
                    "Order confirmed".to_string(),
                    ToastOptions::new()
                        .description("The daemon accepted your order.".to_string())
                        .duration(Duration::from_secs(3)),
                );
            } else {
                let toast = consume_toast();
                toast.info(
                    "Order submitted".to_string(),
                    ToastOptions::new()
                        .description("Waiting for daemon confirmation...".to_string())
                        .duration(Duration::from_secs(3)),
                );
            }
            unsaved.mark_saved(*content_hash.peek());
            let _ = nav.push(Route::MostroTradeDetail {
                order_id: order_id_for_nav,
            });
            submitting.set(false);
        });
    };

    let node_cfg = mostro::MOSTRO_NODE_CONFIG.read().clone();
    let is_cashu_daemon = node_cfg.as_ref().is_some_and(|n| n.is_cashu_escrow());
    let daemon_cashu_mints: Vec<String> = node_cfg
        .as_ref()
        .map(|n| n.all_cashu_mint_urls())
        .unwrap_or_default();
    let in_maintenance = node_cfg.as_ref().is_some_and(|n| n.maintenance_mode);
    let accepted_currencies: Vec<String> = node_cfg
        .as_ref()
        .map(|n| n.fiat_currencies_accepted.clone())
        .unwrap_or_default();
    let max_exp_hours = node_cfg.as_ref().and_then(|n| n.expiration_hours);

    // Live quote, fee & bond calculator using Mostro's canonical formula:
    // `sats = (fiat / spot_price) * 1e8 * (1 - premium / 100)` (`mostro/src/util.rs:83-90`).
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
            let min_f: f64 = range_min.read().parse().unwrap_or(0.0);
            let max_f: f64 = range_max.read().parse().unwrap_or(0.0);
            if let (Some(min_sats), Some(max_sats)) = (
                nostrblue_mostro::sats_from_fiat_with_premium(min_f, spot, prem_val as f64),
                nostrblue_mostro::sats_from_fiat_with_premium(max_f, spot, prem_val as f64),
            ) {
                Some((min_sats, Some(max_sats)))
            } else {
                None
            }
        } else {
            let fa: f64 = fiat_amount.read().parse().unwrap_or(0.0);
            nostrblue_mostro::sats_from_fiat_with_premium(fa, spot, prem_val as f64)
                .map(|s| (s, None))
        }
    } else {
        None
    };

    let ref_sats_for_limits = est_sats_pair.map(|(a, b)| b.unwrap_or(a)).unwrap_or(0);
    let est_split_fee_sats = node_cfg.as_ref().and_then(|n| n.fee).and_then(|fee| {
        if ref_sats_for_limits > 0 {
            Some(((ref_sats_for_limits as f64) * fee / 2.0).round() as u64)
        } else {
            None
        }
    });
    let est_bond_sats = node_cfg.as_ref().and_then(|n| {
        if !n.bond_enabled {
            return None;
        }
        // Honor `bond_apply_to`: `"take"` means only takers pay a bond, not makers.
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
        let pct_sats = n
            .bond_amount_pct
            .map(|p| ((ref_sats_for_limits as f64) * p).round() as u64)
            .unwrap_or(0);
        let base = n.bond_base_amount_sats.unwrap_or(0);
        Some(pct_sats.max(base))
    });
    let sats_limit_warning: Option<String> = node_cfg.as_ref().and_then(|n| {
        if ref_sats_for_limits == 0 {
            return None;
        }
        if let Some(min_s) = n.min_order_amount
            && ref_sats_for_limits < min_s
        {
            return Some(format!(
                "Below daemon minimum ({} sats).",
                crate::utils::format::format_sats_with_separator(min_s)
            ));
        }
        if let Some(max_s) = n.max_order_amount
            && ref_sats_for_limits > max_s
        {
            return Some(format!(
                "Above daemon maximum ({} sats).",
                crate::utils::format::format_sats_with_separator(max_s)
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

    let daemon_header_btn = rsx! {
        button {
            r#type: "button",
            class: "inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-full border border-border bg-card hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer max-w-[180px]",
            onclick: move |_| show_discover_modal.set(true),
            span { class: "truncate", "{active_daemon_name}" }
            ChevronDownIcon { class: "w-3.5 h-3.5 text-muted-foreground shrink-0".to_string() }
        }
    };

    rsx! {
        ComposerShell {
            action: Some(CreateAction::P2pOrder),
            title: "Create P2P Order".to_string(),
            subtitle: Some("Mostro · Peer-to-peer Bitcoin escrow order".to_string()),
            width: ComposerWidth::Studio,
            back_route: Some(Route::MostroHome {}),
            header_actions: Some(daemon_header_btn),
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
                        div { class: "p-3.5 rounded-2xl border border-amber-500/40 bg-amber-500/10 text-amber-700 dark:text-amber-300 text-sm",
                            "This daemon is in maintenance mode — creating new orders is temporarily paused."
                        }
                    }

                    match key_ui_state {
                        CreateOrderKeyUiState::NotInitialized => rsx! {
                            div { class: "p-5 bg-card border border-border rounded-2xl text-sm text-amber-600 dark:text-amber-400",
                                "Mostro keys are initializing. Please wait a moment and refresh."
                            }
                        },
                        CreateOrderKeyUiState::Loading => rsx! {
                            div { class: "p-5 bg-card border border-border rounded-2xl text-sm text-muted-foreground",
                                "Loading Mostro keys..."
                            }
                        },
                        CreateOrderKeyUiState::Error(ref e) => rsx! {
                            div { class: "p-5 bg-card border border-border rounded-2xl text-sm text-red-500",
                                "Error: {e}"
                            }
                        },
                        CreateOrderKeyUiState::Ready => rsx! {
                            div { class: "grid grid-cols-1 lg:grid-cols-12 gap-5 items-start",
                                // Left: Form
                                div { class: "lg:col-span-8",
                                    ComposerCard {
                                        title: Some("Order Parameters".to_string()),
                                        description: Some(
                                            if is_buy {
                                                "As Maker, you pay fiat (or XSL) and receive BTC from escrow once the taker locks funds.".to_string()
                                            } else {
                                                "As Maker, you lock BTC in escrow and receive fiat (or XSL) from the taker.".to_string()
                                            }
                                        ),
                                    // Order type toggle
                                    div { class: "grid grid-cols-2 gap-2 p-1 rounded-xl bg-muted/60 border border-border/70",
                                        button {
                                            r#type: "button",
                                            class: if *order_kind.read() == OrderKind::Sell {
                                                "py-2.5 text-sm font-semibold rounded-lg bg-red-500/15 text-red-600 dark:text-red-400 border border-red-500/40 cursor-pointer"
                                            } else {
                                                "py-2.5 text-sm font-medium rounded-lg text-muted-foreground hover:text-foreground transition cursor-pointer"
                                            },
                                            onclick: move |_| order_kind.set(OrderKind::Sell),
                                            "Sell Bitcoin"
                                        }
                                        button {
                                            r#type: "button",
                                            class: if *order_kind.read() == OrderKind::Buy {
                                                "py-2.5 text-sm font-semibold rounded-lg bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 border border-emerald-500/40 cursor-pointer"
                                            } else {
                                                "py-2.5 text-sm font-medium rounded-lg text-muted-foreground hover:text-foreground transition cursor-pointer"
                                            },
                                            onclick: move |_| order_kind.set(OrderKind::Buy),
                                            "Buy Bitcoin"
                                        }
                                    }

                                    // Fiat currency with daemon-accepted quick chips, XSL preset & autocomplete
                                    div { class: "relative space-y-1.5",
                                        div { class: "flex items-center justify-between gap-2 flex-wrap",
                                            label { class: "text-xs font-medium text-muted-foreground", "Currency" }
                                            button {
                                                r#type: "button",
                                                class: if is_xsl_order {
                                                    "px-2.5 py-0.5 text-xs font-semibold rounded-full bg-teal-600 text-white"
                                                } else {
                                                    "px-2.5 py-0.5 text-xs font-semibold rounded-full border border-teal-500/40 text-teal-700 dark:text-teal-300 hover:bg-teal-500/10 transition"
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
                                                "℈ Trade XSL / BTC"
                                            }
                                        }
                                        if !accepted_currencies.is_empty() {
                                            div { class: "flex flex-wrap gap-1.5",
                                                for curr in accepted_currencies.iter().take(10) {
                                                    {
                                                        let c = curr.clone();
                                                        let active = fc_upper.eq_ignore_ascii_case(&c);
                                                        rsx! {
                                                            button {
                                                                key: "{c}",
                                                                r#type: "button",
                                                                class: if active {
                                                                    "px-2.5 py-0.5 text-xs font-mono font-medium rounded bg-primary text-primary-foreground"
                                                                } else {
                                                                    "px-2.5 py-0.5 text-xs font-mono rounded bg-muted hover:bg-accent text-foreground transition"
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
                                        }
                                        input {
                                            class: "w-full p-2.5 border border-border rounded-xl bg-background text-sm font-mono uppercase focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                            r#type: "text",
                                            placeholder: "USD",
                                            value: "{fiat_code}",
                                            maxlength: "3",
                                            oninput: move |e| {
                                                fiat_code.set(e.value().to_uppercase());
                                                show_suggestions.set(true);
                                            },
                                            onfocus: move |_| show_suggestions.set(true),
                                        }
                                        if let Some(ref warn) = currency_warning {
                                            div { class: "p-2.5 rounded-xl border border-amber-500/40 bg-amber-500/10 text-xs text-amber-700 dark:text-amber-300 flex items-center justify-between gap-2 flex-wrap",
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
                                            div { class: "absolute z-30 w-full mt-1 bg-card border border-border rounded-xl shadow-lg max-h-44 overflow-y-auto scrollbar-styled",
                                                for sug in &suggestions {
                                                    {
                                                        let s_click = sug.clone();
                                                        rsx! {
                                                            button {
                                                                key: "{sug}",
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

                                    // Range toggle
                                    div { class: "flex items-center gap-2",
                                        input {
                                            r#type: "checkbox",
                                            checked: *is_range.read(),
                                            disabled: *crate::stores::mostro::MOSTRO_PRIVACY_MODE.read() || xsl_requires_fixed_sats,
                                            onchange: move |e| {
                                                if !*crate::stores::mostro::MOSTRO_PRIVACY_MODE.read() && !xsl_requires_fixed_sats {
                                                    let checked = e.checked();
                                                    is_range.set(checked);
                                                    if checked {
                                                        sats_amount.set("0".to_string());
                                                        buyer_invoice.set(String::new());
                                                    }
                                                }
                                            },
                                            class: "rounded border-border disabled:opacity-50",
                                            title: "Range orders require rotating trade keys and market pricing.",
                                        }
                                        label {
                                            class: if *crate::stores::mostro::MOSTRO_PRIVACY_MODE.read() || xsl_requires_fixed_sats {
                                                "text-sm text-muted-foreground/60"
                                            } else {
                                                "text-sm"
                                            },
                                            "Range order (min-max fiat amount)"
                                        }
                                    }
                                    if xsl_requires_fixed_sats {
                                        p { class: "text-xs text-teal-700 dark:text-teal-300 -mt-2",
                                            "℈ XSL uses fixed-sats pricing (premium = 0, whole-unit XSL >= 1; 1 XSL = 100,000,000 grains) so it works on any unmodified Mostro daemon."
                                        }
                                    } else if *crate::stores::mostro::MOSTRO_PRIVACY_MODE.read() {
                                        p { class: "text-xs text-muted-foreground/70 -mt-2",
                                            "Range orders require rotating trade keys; disable privacy mode to use them."
                                        }
                                    }

                                    // Fiat amount (or range inputs)
                                    if *is_range.read() {
                                        div { class: "grid grid-cols-2 gap-3",
                                            div {
                                                label { class: "text-xs text-muted-foreground", "Min Fiat ({fc_upper})" }
                                                input {
                                                    class: "w-full mt-1 p-2 border border-border rounded-lg bg-background text-sm tabular-nums",
                                                    r#type: "number",
                                                    placeholder: "50",
                                                    value: "{range_min}",
                                                    oninput: move |e| range_min.set(e.value()),
                                                }
                                            }
                                            div {
                                                label { class: "text-xs text-muted-foreground", "Max Fiat ({fc_upper})" }
                                                input {
                                                    class: "w-full mt-1 p-2 border border-border rounded-lg bg-background text-sm tabular-nums",
                                                    r#type: "number",
                                                    placeholder: "500",
                                                    value: "{range_max}",
                                                    oninput: move |e| range_max.set(e.value()),
                                                }
                                            }
                                        }
                                    } else {
                                        div {
                                            label { class: "text-xs text-muted-foreground", "Fiat Amount ({fc_upper})" }
                                            input {
                                                class: "w-full mt-1 p-2 border border-border rounded-lg bg-background text-sm tabular-nums",
                                                r#type: "number",
                                                placeholder: "100",
                                                value: "{fiat_amount}",
                                                oninput: move |e| fiat_amount.set(e.value()),
                                            }
                                        }
                                    }

                                    // Two-way XSL / BTC rate calculator (Total sats <-> sats/XSL)
                                    if is_xsl_order {
                                        {
                                            let xsl_qty: u64 = fiat_amount.read().trim().parse::<u64>().unwrap_or(0);
                                            let total_sats_u64: u64 = sats_val.max(0) as u64;
                                            let implied_xsl_btc = nostrblue_mostro::scruple::xsl_per_btc(total_sats_u64, xsl_qty);
                                            let implied_usd_xsl = btc_price::get_btc_price("USD").and_then(|btc_usd| {
                                                nostrblue_mostro::scruple::usd_per_xsl(total_sats_u64, xsl_qty, btc_usd)
                                            });
                                            rsx! {
                                                div { class: "p-3 rounded-lg border border-teal-500/35 bg-teal-500/5 space-y-2 text-xs",
                                                    div { class: "flex items-center justify-between gap-2 flex-wrap",
                                                        span { class: "font-semibold text-teal-700 dark:text-teal-300",
                                                            "℈ XSL / BTC Rate Calculator"
                                                        }
                                                        if let Some(usd) = implied_usd_xsl {
                                                            span { class: "text-muted-foreground tabular-nums",
                                                                "Implied: ~${usd:.4} / XSL"
                                                            }
                                                        }
                                                    }
                                                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2",
                                                        div {
                                                            label { class: "text-[11px] text-muted-foreground", "Rate (sats per 1 XSL)" }
                                                            input {
                                                                class: "w-full mt-1 p-2 border border-border rounded-lg bg-background text-sm tabular-nums",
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

                                    // Pricing row: Sats + Premium
                                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                                        div {
                                            label { class: "text-xs text-muted-foreground",
                                                if *is_range.read() {
                                                    "Sats (locked — range orders use market rate)"
                                                } else if prem_val != 0 {
                                                    "Sats (locked — premium set)"
                                                } else {
                                                    "Fixed Sats (0 = market rate)"
                                                }
                                            }
                                            input {
                                                class: "w-full mt-1 p-2 border border-border rounded-lg bg-background text-sm tabular-nums disabled:opacity-50",
                                                r#type: "number",
                                                placeholder: if xsl_requires_fixed_sats { "Total sats (required)" } else { "0 = market rate" },
                                                value: "{sats_amount}",
                                                disabled: sats_locked,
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
                                        }
                                        div {
                                            label { class: "text-xs text-muted-foreground",
                                                if prem_locked {
                                                    "Premium % (locked — fixed sats)"
                                                } else {
                                                    "Premium % (over market)"
                                                }
                                            }
                                            input {
                                                class: "w-full mt-1 p-2 border border-border rounded-lg bg-background text-sm tabular-nums disabled:opacity-50",
                                                r#type: "number",
                                                placeholder: "0",
                                                value: "{premium}",
                                                disabled: prem_locked,
                                                oninput: move |e| premium.set(e.value()),
                                            }
                                        }
                                    }

                                    // Currency-aware payment method chips + free-form input
                                    div { class: "space-y-2",
                                        label { class: "text-xs font-medium text-muted-foreground", "Payment Method(s)" }
                                        div { class: "flex flex-wrap gap-1.5",
                                            for method in suggested_methods.iter() {
                                                {
                                                    let m = method.to_string();
                                                    let selected = current_pm_text
                                                        .split(',')
                                                        .any(|part| part.trim().eq_ignore_ascii_case(&m));
                                                    rsx! {
                                                        button {
                                                            key: "{m}",
                                                            r#type: "button",
                                                            class: if selected {
                                                                "px-2.5 py-1 text-xs font-medium rounded-md bg-primary text-primary-foreground"
                                                            } else {
                                                                "px-2.5 py-1 text-xs rounded-md bg-muted hover:bg-accent text-foreground transition"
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
                                            class: "w-full p-2 border border-border rounded-lg bg-background text-sm",
                                            r#type: "text",
                                            placeholder: "Select chips above or type custom method(s)",
                                            value: "{payment_method}",
                                            oninput: move |e| payment_method.set(e.value()),
                                        }
                                    }

                                    // Cashu Escrow Mint selector (Cashu-mode daemons only)
                                    if is_cashu_daemon {
                                        div { class: "p-3.5 rounded-xl border border-purple-500/30 bg-purple-500/5 space-y-2",
                                            label { class: "inline-flex items-center gap-1.5 text-xs font-semibold text-purple-700 dark:text-purple-300",
                                                ShieldIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                                "Cashu 2-of-3 Escrow Mint"
                                            }
                                            if !daemon_cashu_mints.is_empty() {
                                                div { class: "flex flex-wrap gap-1.5",
                                                    for mint in daemon_cashu_mints.iter() {
                                                        {
                                                            let m = mint.clone();
                                                            let active = cashu_mint_url.read().trim().eq_ignore_ascii_case(&m);
                                                            rsx! {
                                                                button {
                                                                    key: "{m}",
                                                                    r#type: "button",
                                                                    class: if active {
                                                                        "px-2.5 py-1 text-xs font-mono rounded-md bg-purple-600 text-white"
                                                                    } else {
                                                                        "px-2.5 py-1 text-xs font-mono rounded-md bg-muted hover:bg-accent text-foreground transition"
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
                                                    class: "w-full p-2 border border-border rounded-lg bg-background text-xs font-mono",
                                                    r#type: "url",
                                                    placeholder: "https://mint.minibits.cash/Bitcoin",
                                                    value: "{cashu_mint_url}",
                                                    oninput: move |e| cashu_mint_url.set(e.value()),
                                                }
                                                p { class: "text-[11px] text-muted-foreground",
                                                    "This daemon allows any NUT-07/11/12 Cashu mint with an active sat keyset."
                                                }
                                            }
                                        }
                                    }

                                    // Buyer invoice (Lightning buy only, non-range)
                                    if is_buy && !is_cashu_daemon && !*is_range.read() {
                                        ReceiveInvoicePicker {
                                            value: buyer_invoice,
                                            expected_sats: est_sats_pair.map(|(a, _)| a),
                                            is_fixed_sats: sats_val > 0,
                                            label: "Payout Invoice or Lightning Address (optional)".to_string(),
                                            helper_text: Some(
                                                if sats_val > 0 {
                                                    "Optional: supply a Lightning Address or fixed-amount invoice now, or add one after a seller takes your order.".to_string()
                                                } else {
                                                    "For market-priced orders, use a Lightning Address here or wait until take-time to generate an exact BOLT-11 invoice.".to_string()
                                                }
                                            ),
                                            disabled: *submitting.read(),
                                        }
                                    }

                                    // Expiration (capped to daemon expiration_hours when advertised)
                                    div {
                                        div { class: "flex items-center justify-between",
                                            label { class: "text-xs text-muted-foreground", "Expiration" }
                                            if let Some(max_h) = max_exp_hours {
                                                span { class: "text-[11px] text-muted-foreground tabular-nums",
                                                    "Daemon max: {max_h}h"
                                                }
                                            }
                                        }
                                        div { class: "flex gap-2 mt-1",
                                            {
                                                let opts = [
                                                    (ExpirationPreset::OneDay, "1 day"),
                                                    (ExpirationPreset::ThreeDays, "3 days"),
                                                    (ExpirationPreset::SevenDays, "7 days"),
                                                ];
                                                opts.into_iter().map(|(preset, label)| {
                                                    let active = *expiration.read() == preset;
                                                    let exceeds = max_exp_hours.is_some_and(|h| preset.hours() > h);
                                                    let cls = if active {
                                                        "flex-1 py-2 text-sm font-medium rounded-lg bg-primary text-primary-foreground disabled:opacity-40".to_string()
                                                    } else {
                                                        "flex-1 py-2 text-sm font-medium rounded-lg border border-border text-muted-foreground hover:text-foreground transition disabled:opacity-40".to_string()
                                                    };
                                                    rsx! {
                                                        button {
                                                            key: "{label}",
                                                            r#type: "button",
                                                            class: "{cls}",
                                                            disabled: exceeds,
                                                            onclick: move |_| expiration.set(preset),
                                                            "{label}"
                                                        }
                                                    }
                                                })
                                            }
                                        }
                                    }

                                    if let Some(err) = error.read().as_ref() {
                                        div { class: "p-3 bg-red-500/10 border border-red-500/30 rounded-lg text-sm text-red-600 dark:text-red-400",
                                            "{err}"
                                        }
                                    }

                                    button {
                                        class: "w-full px-4 py-3 bg-primary text-primary-foreground rounded-xl text-sm font-semibold hover:bg-primary/90 transition disabled:opacity-50 cursor-pointer",
                                        disabled: *submitting.read()
                                            || in_maintenance
                                            || crate::stores::mostro::is_restore_in_progress(),
                                        onclick: on_submit,
                                        if *submitting.read() {
                                            span { class: "inline-block w-4 h-4 border-2 border-current border-t-transparent rounded-full animate-spin mr-2" }
                                            "Creating..."
                                        } else if in_maintenance {
                                            "Daemon in Maintenance"
                                        } else if crate::stores::mostro::is_restore_in_progress() {
                                            "Restore in progress…"
                                        } else {
                                            "Publish Order"
                                        }
                                    }
                                    }
                                }

                                // Right: Live Quote, Fee & Bond Calculator
                                div { class: "lg:col-span-4 lg:sticky lg:top-20",
                                    ComposerCard {
                                        title: Some("Live Order Preview".to_string()),
                                        description: Some(format!("Daemon: {active_daemon_name}")),
                                    div { class: "space-y-2 text-xs tabular-nums",
                                        div { class: "flex justify-between",
                                            span { class: "text-muted-foreground", "Maker Side" }
                                            span { class: "font-semibold",
                                                if is_buy { "Buy BTC" } else { "Sell BTC" }
                                            }
                                        }
                                        div { class: "flex justify-between",
                                            span { class: "text-muted-foreground", "Taker sees" }
                                            span { class: "font-medium text-foreground",
                                                if is_buy { "Sell BTC to you" } else { "Buy BTC from you" }
                                            }
                                        }
                                        if let Some(spot) = spot_btc_price {
                                            div { class: "flex justify-between",
                                                span { class: "text-muted-foreground", "Spot BTC/{fc_upper}" }
                                                span { class: "font-medium",
                                                    "{spot.round() as u64} {fc_upper}"
                                                }
                                            }
                                        }
                                        if let Some(eff) = eff_btc_price {
                                            if prem_val != 0 {
                                                div { class: "flex justify-between",
                                                    span { class: "text-muted-foreground", "Effective ({prem_val:+}%)" }
                                                    span { class: "font-medium",
                                                        "{eff.round() as u64} {fc_upper}"
                                                    }
                                                }
                                            }
                                        }
                                        div { class: "flex justify-between pt-2 border-t border-border/60",
                                            span { class: "text-muted-foreground", "Estimated Sats" }
                                            span { class: "font-semibold text-foreground",
                                                match est_sats_pair {
                                                    Some((min_s, Some(max_s))) => format!(
                                                        "{} – {}",
                                                        crate::utils::format::format_sats_with_separator(min_s),
                                                        crate::utils::format::format_sats_with_separator(max_s),
                                                    ),
                                                    Some((s, None)) => format!(
                                                        "{} sats",
                                                        crate::utils::format::format_sats_with_separator(s),
                                                    ),
                                                    None => "Enter fiat amount".to_string(),
                                                }
                                            }
                                        }
                                        if let Some(fee_sats) = est_split_fee_sats {
                                            div { class: "flex justify-between",
                                                span { class: "text-muted-foreground", "Your half of fee" }
                                                span { "~{crate::utils::format::format_sats_with_separator(fee_sats)} sats" }
                                            }
                                        }
                                        if let Some(bond_sats) = est_bond_sats {
                                            div { class: "flex justify-between",
                                                span { class: "text-muted-foreground", "Est. anti-abuse bond" }
                                                span { class: "text-amber-600 dark:text-amber-400 font-medium",
                                                    "~{crate::utils::format::format_sats_with_separator(bond_sats)} sats"
                                                }
                                            }
                                        }
                                        if let Some(ref cfg) = node_cfg {
                                            if let (Some(min_s), Some(max_s)) = (cfg.min_order_amount, cfg.max_order_amount) {
                                                div { class: "flex justify-between pt-2 border-t border-border/60 text-muted-foreground",
                                                    span { "Daemon limits" }
                                                    span {
                                                        "{crate::utils::format::format_sats_with_separator(min_s)} – {crate::utils::format::format_sats_with_separator(max_s)} sats"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    if let Some(ref warn) = sats_limit_warning {
                                        div { class: "p-2.5 rounded-xl border border-amber-500/40 bg-amber-500/10 text-xs text-amber-700 dark:text-amber-300",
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
