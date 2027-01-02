//! Dedicated Payments & Wallets Settings Portal (`/settings/payments`).
//!
//! Asset-First architecture:
//! - Turn payments completely ON or OFF (opt-in freedom)
//! - Organize providers under their settlement currency (**Bitcoin** `BTC / sats`
//!   and opt-in **Scruple** `XSL / ℈`), enabling any combination simultaneously
//! - Reorder spend priority strictly within each currency without hidden-rail glitches
//! - Manage cross-asset options (`NIP-A3 PayTo`, always-show-picker, secondary display currency)
//! - Manage the Unified 24-Word BIP-39 Funding Key (omitted on `playstore` where
//!   all Funding-Key-derived wallets are compiled out) and Mempool Explorer endpoint.

use std::collections::HashMap;

use super::catalog::SettingsCategory;
use super::shell::SettingsShell;
#[cfg(any(feature = "cashu", feature = "scruple", feature = "bch", feature = "btc", feature = "spark"))]
use crate::components::icons::ExternalLinkIcon;
#[cfg(any(feature = "cashu", feature = "mostro", feature = "scruple", feature = "bch", feature = "btc", feature = "spark"))]
use crate::components::icons::KeyIcon;
#[cfg(feature = "bch")]
use crate::components::icons::BchIcon;
#[cfg(feature = "scruple")]
use crate::components::icons::ScrupleIcon;
#[cfg(feature = "cashu")]
use crate::components::icons::WalletIcon;
use crate::components::icons::{
    BitcoinIcon, BoltIcon, CheckCircleIcon, ChevronDownIcon, ChevronUpIcon, GlobeIcon, PlusIcon,
    RefreshIcon, ShieldIcon, XIcon,
};
#[cfg(feature = "mostro")]
use crate::components::SettingsNavRow;
use crate::components::{CopyButton, NwcSetupModal, QrCodeSvg, SettingsStatusPill, SettingsTone};
use crate::hooks::use_stale_guard;
#[cfg(feature = "web")]
use crate::platform::lightning;
#[cfg(any(feature = "cashu", feature = "mostro", feature = "scruple", feature = "bch", feature = "btc", feature = "spark"))]
use crate::routes::Route;
#[cfg(any(feature = "cashu", feature = "mostro", feature = "scruple", feature = "bch", feature = "btc", feature = "spark"))]
use crate::stores::onboarding;
use crate::services::payments::{btc_price, quick_zap};
use crate::stores::{auth_store, bolt12_store, nostr_client, nwc_store, relay, settings_store};
use crate::utils::bolt11::{validate_invoice, InvoiceExpectation};
use crate::utils::nips::dip03::ZapVisibility;
use dioxus::prelude::*;
#[cfg(feature = "bch")]
use nostrblue_protocol::bch_tips::format_bch_auto;
use nostrblue_protocol::nip99_commerce::format_sats_exact;
use nostrblue_protocol::nips::bolt12;
#[cfg(feature = "scruple")]
use nostrblue_protocol::scruple_tips::format_scruple_auto;
use nostrblue_protocol::validation::validate_user_configured_http_url;
#[cfg(any(feature = "cashu", feature = "mostro", feature = "scruple", feature = "bch", feature = "btc", feature = "spark"))]
use nostrblue_protocol::wallet_keys::derivation_paths;
use nostrblue_protocol::wallet_keys::{find_rail_spec, rail_ids, PaymentAssetKind};

#[derive(Clone, Debug, PartialEq, Eq)]
struct ValidatedSettingsNwcBolt11 {
    invoice: String,
    sats: u64,
    amount_msats_override: Option<u64>,
}

fn settings_nwc_invoice_is_amountless(raw: &str) -> bool {
    let cleaned = nostrblue_protocol::nips::spark_uri::strip_lightning_uri_prefix(raw).trim();
    if cleaned.is_empty() {
        return false;
    }
    validate_invoice(cleaned, InvoiceExpectation::default())
        .ok()
        .is_some_and(|inv| inv.amount_milli_satoshis().is_none())
}

fn validate_settings_nwc_bolt11(
    raw: &str,
    explicit_sats_str: &str,
) -> Result<ValidatedSettingsNwcBolt11, String> {
    let cleaned = nostrblue_protocol::nips::spark_uri::strip_lightning_uri_prefix(raw)
        .trim()
        .to_string();
    if cleaned.is_empty() {
        return Err("Paste a BOLT11 Lightning invoice (lnbc1…).".to_string());
    }
    let parsed = validate_invoice(&cleaned, InvoiceExpectation::default())?;
    if let Some(msats) = parsed.amount_milli_satoshis() {
        if msats == 0 || !msats.is_multiple_of(1000) {
            return Err(
                "Invoice must specify a positive whole-satoshi amount (0-msat and sub-satoshi invoices are not supported here)."
                    .to_string(),
            );
        }
        return Ok(ValidatedSettingsNwcBolt11 {
            invoice: cleaned,
            sats: msats / 1000,
            amount_msats_override: None,
        });
    }
    let sats = explicit_sats_str
        .trim()
        .parse::<u64>()
        .ok()
        .filter(|&s| s > 0)
        .ok_or_else(|| {
            "Amountless invoices require entering an explicit positive satoshi amount for safety."
                .to_string()
        })?;
    let msats = sats
        .checked_mul(1000)
        .ok_or_else(|| "Amount is too large.".to_string())?;
    Ok(ValidatedSettingsNwcBolt11 {
        invoice: cleaned,
        sats,
        amount_msats_override: Some(msats),
    })
}

async fn pay_settings_nwc_bolt11(validated: ValidatedSettingsNwcBolt11) -> nwc_store::NwcPayOutcome {
    let Some(msats) = validated.amount_msats_override else {
        return nwc_store::pay_invoice_verified(validated.invoice).await;
    };
    let Some(client) = nwc_store::NWC_CLIENT.peek().clone() else {
        return nwc_store::NwcPayOutcome::Failed("NWC not connected".to_string());
    };
    let decoded_payment_hash = validated
        .invoice
        .trim()
        .parse::<lightning_invoice::Bolt11Invoice>()
        .ok()
        .map(|inv| inv.payment_hash().to_string());
    use nostr::nips::nip47::{LookupInvoiceRequest, PayInvoiceRequest, TransactionState};
    let req = PayInvoiceRequest {
        id: None,
        invoice: validated.invoice.clone(),
        amount: Some(msats),
    };
    match client.pay_invoice(req).await {
        Ok(resp) => {
            let _ = nwc_store::refresh_balance().await;
            let preimage = (!resp.preimage.trim().is_empty()).then_some(resp.preimage);
            nwc_store::NwcPayOutcome::Paid {
                preimage,
                fees_paid: resp.fees_paid,
            }
        }
        Err(err) => {
            let err_msg = err.to_string();
            let lookup_res = client
                .lookup_invoice(LookupInvoiceRequest {
                    invoice: Some(validated.invoice),
                    payment_hash: decoded_payment_hash,
                })
                .timeout(std::time::Duration::from_secs(10))
                .await;
            match lookup_res {
                Ok(tx) => {
                    let settled = matches!(
                        tx.state,
                        Some(TransactionState::Settled | TransactionState::Accepted)
                    ) || tx.settled_at.is_some_and(|t| t.as_secs() > 0)
                        || tx.preimage.as_deref().is_some_and(|p| !p.trim().is_empty());
                    if settled {
                        let _ = nwc_store::refresh_balance().await;
                        nwc_store::NwcPayOutcome::Paid {
                            preimage: tx.preimage.filter(|p| !p.trim().is_empty()),
                            fees_paid: Some(tx.fees_paid),
                        }
                    } else if matches!(
                        tx.state,
                        Some(TransactionState::Failed | TransactionState::Expired)
                    ) {
                        nwc_store::NwcPayOutcome::Failed(err_msg)
                    } else {
                        nwc_store::NwcPayOutcome::Ambiguous(format!(
                            "NWC payment outcome could not be confirmed ({err_msg}). Check your wallet before retrying."
                        ))
                    }
                }
                Err(lookup_err) => {
                    let lookup_msg = lookup_err.to_string().to_ascii_lowercase();
                    if lookup_msg.contains("not_found") || lookup_msg.contains("not found") {
                        nwc_store::NwcPayOutcome::Failed(err_msg)
                    } else {
                        nwc_store::NwcPayOutcome::Ambiguous(format!(
                            "NWC payment outcome could not be confirmed ({err_msg}). Check your wallet before retrying."
                        ))
                    }
                }
            }
        }
    }
}

fn format_nwc_badge(balance_msats: Option<u64>, hide_balances: bool) -> String {
    match balance_msats {
        Some(_) if hide_balances => "••••".to_string(),
        Some(bal_msats) => format_sats_exact(bal_msats / 1000),
        None => "Connected".to_string(),
    }
}

fn format_nwc_tx_amount(is_in: bool, sats: u64, hide_balances: bool) -> String {
    if hide_balances {
        "••••".to_string()
    } else {
        let sign = if is_in { "+" } else { "-" };
        format!("{sign}{}", format_sats_exact(sats))
    }
}

#[cfg(feature = "spark")]
fn format_spark_ready_badge(sats: u64, fiat: Option<&str>, hide_balances: bool) -> String {
    if hide_balances {
        "••••".to_string()
    } else {
        match fiat {
            Some(fiat) => format!("{} · ≈ {fiat}", format_sats_exact(sats)),
            None => format_sats_exact(sats),
        }
    }
}

#[cfg(feature = "cashu")]
fn format_cashu_badge(sats: u64, mint_count: usize, hide_balances: bool) -> String {
    if hide_balances {
        format!("•••• · {mint_count} mints")
    } else {
        format!("{} · {mint_count} mints", format_sats_exact(sats))
    }
}

#[cfg(feature = "scruple")]
fn format_scruple_badge(grains: u64, fed_count: usize, hide_balances: bool) -> String {
    if hide_balances {
        format!("•••• · {fed_count} fed(s)")
    } else {
        format!("{} · {fed_count} fed(s)", format_scruple_auto(grains))
    }
}

#[cfg(feature = "bch")]
fn format_bch_badge(
    sats: u64,
    fiat: Option<&str>,
    utxo_count: usize,
    hide_balances: bool,
) -> String {
    if hide_balances {
        format!("•••• · {utxo_count} UTXO(s)")
    } else if let Some(fiat) = fiat {
        format!("{} ({fiat}) · {utxo_count} UTXO(s)", format_bch_auto(sats))
    } else {
        format!("{} · {utxo_count} UTXO(s)", format_bch_auto(sats))
    }
}

/// Validate an optional custom Bitcoin L1 Esplora HTTP API endpoint.
///
/// Empty input clears the override (`Ok(None)`). Non-empty input must be an
/// `https://` clearnet URL, an `http://*.onion` URL (for Tor/SOCKS5h), or a
/// local/LAN `http(s)://` self-hosted Esplora URL without embedded credentials.
fn validate_esplora_endpoint_input(raw: &str) -> Result<Option<String>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let parsed = validate_user_configured_http_url(trimmed, true)?;
    Ok(Some(parsed.as_str().trim_end_matches('/').to_string()))
}

/// Validate, canonicalize, and append a Bitcoin mainnet BOLT12 offer (`lno1…`)
/// into the editable `kind:10058` list while rejecting duplicates.
fn add_validated_bolt12_offer(existing: &mut Vec<String>, raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Enter a BOLT12 offer starting with lno1…".to_string());
    }
    let canonical = bolt12::canonicalize_mainnet_bolt12_offer(trimmed)?;
    if existing
        .iter()
        .any(|item| item.eq_ignore_ascii_case(&canonical))
    {
        return Err("This BOLT12 offer is already in your list.".to_string());
    }
    existing.push(canonical.clone());
    Ok(canonical)
}

/// Format a compact amount/currency badge for a decoded BOLT12 offer.
fn format_bolt12_offer_badge(offer: &str) -> String {
    match bolt12::decode_bolt12_offer(offer) {
        Ok(summary) => {
            if let Some(msats) = summary.amount_msat {
                if msats.is_multiple_of(1_000) {
                    format_sats_exact(msats / 1_000)
                } else {
                    format!("{msats} msat")
                }
            } else if let (Some(curr), Some(raw_amt)) = (summary.currency, summary.raw_amount) {
                format!("{raw_amt} {curr}")
            } else {
                "Amountless".to_string()
            }
        }
        Err(_) => "Offer".to_string(),
    }
}

/// Shorten a long `lno1…` string for readable display.
fn shorten_bolt12_offer(offer: &str) -> String {
    if offer.is_ascii() && offer.len() > 38 {
        format!("{}…{}", &offer[..22], &offer[offer.len() - 12..])
    } else {
        offer.to_string()
    }
}

#[component]
pub fn SettingsPayments() -> Element {
    rsx! {
        crate::components::PrivacyLockGate {
            scope: crate::stores::privacy_lock::LockScope::Wallet,
            label: Some("Payment Settings".to_string()),
            SettingsPaymentsInner {}
        }
    }
}

#[component]
fn SettingsPaymentsInner() -> Element {
    let mut show_nwc_modal = use_signal(|| false);
    let mut show_nwc_pay = use_signal(|| false);
    let mut nwc_pay_invoice_input = use_signal(String::new);
    let mut nwc_pay_amount_input = use_signal(String::new);
    let mut nwc_paying = use_signal(|| false);
    let mut nwc_pay_error = use_signal(|| None::<String>);
    let mut nwc_pay_success = use_signal(|| None::<String>);
    let mut nwc_pay_ambiguous = use_signal(|| None::<String>);
    let mut show_nwc_receive = use_signal(|| false);
    let mut nwc_recv_amount_input = use_signal(String::new);
    let mut nwc_recv_memo_input = use_signal(String::new);
    let mut nwc_creating_invoice = use_signal(|| false);
    let mut nwc_generated_invoice = use_signal(|| None::<String>);
    let mut nwc_recv_error = use_signal(|| None::<String>);
    let nwc_action_guard = use_stale_guard();
    let mut show_txs = use_signal(|| false);
    let mut loading_txs = use_signal(|| false);
    let mut txs_error = use_signal(|| None::<String>);
    let mut transactions = use_signal(Vec::<nwc::prelude::LookupInvoiceResponse>::new);
    let mut mempool_input = use_signal(|| settings_store::SETTINGS.peek().mempool_endpoint.clone());
    let mut mempool_saved = use_signal(|| false);
    let mut esplora_input = use_signal(|| {
        settings_store::SETTINGS
            .peek()
            .payments
            .esplora_endpoint
            .clone()
            .unwrap_or_default()
    });
    let mut esplora_dirty = use_signal(|| false);
    let mut esplora_error = use_signal(|| None::<String>);
    let mut esplora_saved = use_signal(|| false);
    let mut bolt12_offers = use_signal(Vec::<String>::new);
    let mut bolt12_saved_offers = use_signal(Vec::<String>::new);
    let mut bolt12_input = use_signal(String::new);
    let mut bolt12_input_error = use_signal(|| None::<String>);
    let mut bolt12_loading = use_signal(|| false);
    let mut bolt12_saving = use_signal(|| false);
    let mut bolt12_status = use_signal(|| None::<Result<String, String>>);
    let bolt12_stale = use_stale_guard();
    let mut zap_presets_input = use_signal(|| {
        quick_zap::format_presets_csv(&settings_store::SETTINGS.peek().payments.zap_preset_amounts)
    });
    let mut zap_presets_dirty = use_signal(|| false);
    let mut zap_presets_error = use_signal(|| None::<String>);
    let mut zap_presets_saved = use_signal(|| false);
    use_effect(move || {
        let synced_presets = quick_zap::current_zap_presets_tracked();
        if !*zap_presets_dirty.peek() {
            zap_presets_input.set(quick_zap::format_presets_csv(&synced_presets));
        }
    });
    use_effect(move || {
        let synced_esplora = settings_store::SETTINGS
            .read()
            .payments
            .esplora_endpoint
            .clone()
            .unwrap_or_default();
        if !*esplora_dirty.peek() {
            esplora_input.set(synced_esplora);
        }
    });
    use_effect(move || {
        let pubkey_opt = auth_store::AUTH_STATE.read().pubkey.clone();
        let has_signer_now = *nostr_client::HAS_SIGNER.read();
        let relays_ready = *relay::USER_RELAYS_APPLIED.read();
        let stamp = bolt12_stale.bump();
        let Some(pubkey) = pubkey_opt else {
            bolt12_offers.set(Vec::new());
            bolt12_saved_offers.set(Vec::new());
            bolt12_loading.set(false);
            bolt12_status.set(None);
            return;
        };
        if let Some(cached) = bolt12_store::peek_cached_bolt12_offers(&pubkey) {
            let cur = bolt12_offers.peek().clone();
            let saved = bolt12_saved_offers.peek().clone();
            if cur == saved {
                bolt12_offers.set(cached.clone());
            }
            bolt12_saved_offers.set(cached);
        }
        if !has_signer_now || !relays_ready {
            bolt12_loading.set(false);
            return;
        }
        bolt12_loading.set(true);
        spawn(async move {
            let fetched = bolt12_store::fetch_recipient_bolt12_offers(&pubkey).await;
            if bolt12_stale.is_stale(stamp) {
                return;
            }
            let cur = bolt12_offers.peek().clone();
            let saved = bolt12_saved_offers.peek().clone();
            if cur == saved {
                bolt12_offers.set(fetched.clone());
            }
            bolt12_saved_offers.set(fetched);
            bolt12_loading.set(false);
        });
    });
    // Remember previously enabled providers per asset within this session so
    // toggling an entire currency off and back on restores the user's exact setup.
    let mut asset_rail_memory = use_signal(HashMap::<PaymentAssetKind, Vec<String>>::new);

    #[cfg(feature = "bch")]
    let mut bch_publish_busy = use_signal(|| false);
    #[cfg(feature = "bch")]
    let mut bch_publish_status = use_signal(|| Option::<Result<String, String>>::None);
    #[cfg(feature = "scruple")]
    let mut scruple_publish_busy = use_signal(|| false);
    #[cfg(feature = "scruple")]
    let mut scruple_publish_status = use_signal(|| Option::<Result<String, String>>::None);
    #[cfg(feature = "spark")]
    let mut spark_publish_busy = use_signal(|| false);
    #[cfg(feature = "spark")]
    let mut spark_publish_status = use_signal(|| Option::<Result<String, String>>::None);

    let settings = settings_store::SETTINGS.read().clone();
    let payments = settings.payments.clone();
    let hide_balances = payments.hide_wallet_balances;
    let nwc_status = nwc_store::NWC_STATUS.read().clone();
    let nwc_balance = *nwc_store::NWC_BALANCE.read();
    let nwc_bolt12_ready = nwc_store::supports_bolt12_pay_tracked();
    let auth_pubkey = auth_store::AUTH_STATE.read().pubkey.clone();
    let has_signer_global = *nostr_client::HAS_SIGNER.read();
    #[cfg(feature = "web")]
    let has_webln = lightning::webln_available();

    #[cfg(any(feature = "cashu", feature = "mostro", feature = "scruple", feature = "bch", feature = "btc", feature = "spark"))]
    let (has_funds_key, is_pq_funds_key) = {
        let _fk_modal_tick = *onboarding::FUNDS_KEY_MODAL_OPEN.read();
        let funds_word_count = onboarding::funds_mnemonic_word_count();
        (funds_word_count.is_some(), funds_word_count == Some(24))
    };

    #[cfg(feature = "cashu")]
    let cashu_balance_sats = crate::services::payments::coordinator::total_cashu_balance_sats();
    #[cfg(feature = "cashu")]
    let cashu_mint_count = crate::stores::cashu::get_mints().len();
    #[cfg(feature = "spark")]
    let (spark_status, spark_balance_sats, spark_ln_addr, spark_key_source, spark_published_lud16) = {
        use crate::stores::spark::{SparkWalletStoreStoreExt, SPARK_WALLET};
        let store = SPARK_WALLET.resolve();
        let st = store.status().read().clone();
        let bal = *store.balance_sats().read();
        let ln = store
            .lightning_address()
            .read()
            .as_ref()
            .map(|a| a.lightning_address.clone());
        let src = *store.key_source().read();
        let pub_lud16 = store.prefs().read().last_published_lud16.clone();
        (st, bal, ln, src, pub_lud16)
    };
    #[cfg(feature = "spark")]
    let spark_fiat_text = crate::services::payments::btc_price::sats_to_fiat(
        spark_balance_sats,
        &payments.display_currency,
    )
    .map(|v| {
        nostrblue_protocol::nip99_commerce::format_market_price_compact(
            v,
            &payments.display_currency,
        )
    });
    #[cfg(feature = "scruple")]
    let (scruple_total_grains, scruple_fed_count, scruple_l1_addr, scruple_has_10022, scruple_published_l1) = {
        use crate::stores::scruple::SCRUPLE_WALLET;
        let store = SCRUPLE_WALLET.resolve();
        let snapshot = store.read();
        let pub_l1 = crate::stores::scruple::get_own_nipa3_scruple_address_tracked()
            .or_else(|| snapshot.prefs.last_published_l1_payto_address.clone());
        (
            snapshot.total_balance_grains(),
            snapshot.federations.len(),
            snapshot.current_l1_address.clone(),
            snapshot.my_tip_config.is_some(),
            pub_l1,
        )
    };
    #[cfg(feature = "bch")]
    let (bch_spendable_sats, bch_utxo_count, bch_receive_addr, bch_published_addr) = {
        use crate::stores::bch::{BchWalletStoreStoreExt, BCH_WALLET};
        let store = BCH_WALLET.resolve();
        let spendable = *store.spendable_sats().read();
        let utxos = *store.utxo_count().read();
        let recv = store.current_receive_address().read().clone();
        let pub_addr = store
            .published_tip_address()
            .read()
            .clone()
            .or_else(|| store.prefs().read().last_published_address.clone())
            .or_else(|| {
                crate::stores::auth_store::get_pubkey().and_then(|pk| {
                    crate::stores::bch::get_recipient_info_tracked(&pk)
                        .and_then(|info| info.primary_address().map(str::to_string))
                })
            });
        (spendable, utxos, recv, pub_addr)
    };
    #[cfg(feature = "bch")]
    let bch_fiat_text = crate::services::payments::btc_price::bch_sats_to_fiat(
        bch_spendable_sats,
        &payments.display_currency,
    )
    .map(|v| {
        nostrblue_protocol::nip99_commerce::format_market_price_compact(
            v,
            &payments.display_currency,
        )
    });

    let effective_rails = payments.effective_ordered_rails(&settings);
    let btc_rails = payments.effective_ordered_rails_for_asset(PaymentAssetKind::BtcSats, &settings);
    let btc_enabled = payments.is_asset_enabled(PaymentAssetKind::BtcSats, &settings);
    let scruple_rails =
        payments.effective_ordered_rails_for_asset(PaymentAssetKind::ScrupleGrains, &settings);
    #[cfg(feature = "scruple")]
    let scruple_enabled = payments.is_asset_enabled(PaymentAssetKind::ScrupleGrains, &settings);
    let bch_rails = payments.effective_ordered_rails_for_asset(PaymentAssetKind::BchSats, &settings);
    #[cfg(feature = "bch")]
    let bch_enabled = payments.is_asset_enabled(PaymentAssetKind::BchSats, &settings);

    let is_effective_rail = |id: &str| effective_rails.iter().any(|r| r == id);

    let active_asset_tickers: Vec<&'static str> = {
        let mut t = Vec::new();
        if !btc_rails.is_empty() {
            t.push("BTC");
        }
        if !scruple_rails.is_empty() {
            t.push("XSL");
        }
        if !bch_rails.is_empty() {
            t.push("BCH");
        }
        t
    };
    let total_active_providers = btc_rails.len() + scruple_rails.len() + bch_rails.len();
    let wallets_badge_text = if !payments.enabled {
        "Off".to_string()
    } else if active_asset_tickers.is_empty() {
        "0 providers active".to_string()
    } else if active_asset_tickers.len() == 1 {
        format!("{} · {} active", active_asset_tickers[0], total_active_providers)
    } else {
        format!(
            "{} · {} providers",
            active_asset_tickers.join(" + "),
            total_active_providers
        )
    };
    let nwc_badge_text = format_nwc_badge(nwc_balance, hide_balances);

    let page_subtitle = if cfg!(all(feature = "scruple", feature = "bch")) {
        "Bitcoin, Bitcoin Cash & Scruple providers, priority order, display currency, and funding key"
    } else if cfg!(feature = "bch") {
        "Bitcoin & Bitcoin Cash providers, priority order, display currency, and funding key"
    } else if cfg!(feature = "scruple") {
        "Bitcoin & Scruple providers, priority order, display currency, and funding key"
    } else if cfg!(any(feature = "cashu", feature = "spark", feature = "btc")) {
        "Bitcoin providers (On-Chain, Spark Lightning, Cashu, NWC, QR), priority order, currency, and funding key"
    } else {
        "Bitcoin providers (NWC, QR invoices), priority order, and display currency"
    };

    let btc_rails_for_toggle = btc_rails.clone();
    #[cfg(feature = "scruple")]
    let scruple_rails_for_toggle = scruple_rails.clone();
    #[cfg(feature = "bch")]
    let bch_rails_for_toggle = bch_rails.clone();

    rsx! {
        SettingsShell {
            active_category: SettingsCategory::Payments,
            page_title: "Payments & Wallets".to_string(),
            page_subtitle: Some(page_subtitle.to_string()),
            header_right: Some(rsx! {
                SettingsStatusPill {
                    label: wallets_badge_text.clone(),
                    tone: if payments.enabled && total_active_providers > 0 {
                        SettingsTone::Amber
                    } else {
                        SettingsTone::Neutral
                    },
                }
            }),

            div { class: "space-y-6",
                // ── 1. Master Enable + Display Currency Card ──
                section { class: "rounded-2xl border border-border bg-card p-5 space-y-4",
                    div { class: "flex items-start justify-between gap-4",
                        div { class: "space-y-1",
                            h2 { class: "text-base font-semibold text-foreground",
                                "Enable In-App Payments"
                            }
                            p { class: "text-xs text-muted-foreground leading-relaxed",
                                "Turn payments on to select your currencies and connect any combination of providers side-by-side, or turn payments off completely."
                            }
                        }
                        label { class: "relative inline-flex items-center cursor-pointer shrink-0 mt-0.5",
                            input {
                                r#type: "checkbox",
                                class: "sr-only peer",
                                checked: payments.enabled,
                                onchange: move |evt| {
                                    let next = evt.checked();
                                    spawn(async move {
                                        settings_store::set_payments_enabled(next).await;
                                    });
                                },
                            }
                            div { class: "w-11 h-6 bg-muted peer-focus:outline-hidden rounded-full peer peer-checked:after:translate-x-full after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-background after:border after:border-border after:rounded-full after:h-5 after:w-5 after:transition-all peer-checked:bg-primary" }
                        }
                    }

                    // Display Currency Row
                    div { class: "pt-4 border-t border-border/60 flex flex-wrap items-center justify-between gap-3",
                        div {
                            span { class: "text-sm font-medium text-foreground block",
                                "Secondary Display Currency"
                            }
                            span { class: "text-xs text-muted-foreground",
                                "Listings always show their native price first, with live conversion in this currency or sats."
                            }
                        }
                        select {
                            class: "px-3 py-1.5 rounded-lg border border-border bg-background text-sm text-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                            value: "{payments.display_currency}",
                            onchange: move |evt| {
                                let curr = evt.value();
                                spawn(async move {
                                    settings_store::set_payments_display_currency(curr).await;
                                });
                            },
                            for opt in btc_price::SUPPORTED_FIAT_CURRENCIES {
                                option {
                                    key: "{opt.code}",
                                    value: "{opt.code}",
                                    selected: payments.display_currency.eq_ignore_ascii_case(opt.code),
                                    "{opt.label}"
                                }
                            }
                        }
                    }
                }

                // ── 2. Asset-First Currencies & Payment Providers ──
                section { class: "rounded-2xl border border-border bg-card p-5 space-y-5",
                    div { class: "space-y-1",
                        h2 { class: "text-base font-semibold text-foreground",
                            "Currencies & Payment Providers"
                        }
                        p { class: "text-xs text-muted-foreground",
                            "Enable a currency, then choose how you want to interact with it. Every enabled provider appears when zapping or checking out."
                        }
                    }

                    // ── Asset Container A: Bitcoin (BTC / sats) ──
                    div { class: "rounded-xl border border-border/80 bg-muted/15 p-4 space-y-4",
                        div { class: "flex items-start justify-between gap-3",
                            div { class: "flex items-start gap-2.5 min-w-0",
                                div { class: "w-10 h-10 rounded-xl bg-orange-500/12 border border-orange-500/25 flex items-center justify-center shrink-0",
                                    BitcoinIcon { class: "w-5 h-5 text-orange-500" }
                                }
                                div { class: "min-w-0",
                                    div { class: "flex flex-wrap items-center gap-2",
                                        h3 { class: "text-sm font-bold text-foreground",
                                            "Bitcoin"
                                        }
                                        span { class: "text-[11px] font-medium px-2 py-0.5 rounded-full bg-orange-500/12 text-orange-700 dark:text-orange-300",
                                            "BTC · sats"
                                        }
                                        span { class: "text-[11px] font-medium px-2 py-0.5 rounded-full bg-muted text-muted-foreground",
                                            if !payments.enabled || btc_rails.is_empty() {
                                                "Off"
                                            } else if btc_rails.len() == 1 {
                                                "1 provider"
                                            } else {
                                                "{btc_rails.len()} providers"
                                            }
                                        }
                                    }
                                    p { class: "text-xs text-muted-foreground mt-0.5",
                                        "Send zaps, pay Lightning invoices, and shop on Marketplace using any combination of Bitcoin providers."
                                    }
                                }
                            }
                            label { class: "relative inline-flex items-center cursor-pointer shrink-0 mt-0.5",
                                input {
                                    r#type: "checkbox",
                                    class: "sr-only peer",
                                    checked: payments.enabled && btc_enabled,
                                    disabled: !payments.enabled,
                                    onchange: move |evt| {
                                        let next = evt.checked();
                                        if !next {
                                            asset_rail_memory
                                                .write()
                                                .insert(PaymentAssetKind::BtcSats, btc_rails_for_toggle.clone());
                                            spawn(async move {
                                                settings_store::toggle_payment_asset(
                                                    PaymentAssetKind::BtcSats,
                                                    false,
                                                    None,
                                                )
                                                .await;
                                            });
                                        } else {
                                            let saved = asset_rail_memory
                                                .peek()
                                                .get(&PaymentAssetKind::BtcSats)
                                                .cloned();
                                            spawn(async move {
                                                settings_store::toggle_payment_asset(
                                                    PaymentAssetKind::BtcSats,
                                                    true,
                                                    saved,
                                                )
                                                .await;
                                            });
                                        }
                                    },
                                }
                                div { class: "w-10 h-5 bg-muted rounded-full peer peer-checked:after:translate-x-full after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-background after:border after:border-border after:rounded-full after:h-4 after:w-4 after:transition-all peer-checked:bg-primary peer-disabled:opacity-50" }
                            }
                        }

                        // Nested Bitcoin providers
                        div { class: "space-y-3",
                            // 0. Spark Bitcoin Lightning (Full / FOSS builds only)
                            {
                                #[cfg(feature = "spark")]
                                {
                                    use crate::stores::spark::{SparkKeySource, SparkWalletStatus};
                                    let spark_on = is_effective_rail(rail_ids::SPARK);
                                    let spark_ready = spark_status == SparkWalletStatus::Ready;
                                    let spark_badge = match &spark_status {
                                        SparkWalletStatus::Ready => format_spark_ready_badge(
                                            spark_balance_sats,
                                            spark_fiat_text.as_deref(),
                                            hide_balances,
                                        ),
                                        SparkWalletStatus::Loading => "Connecting…".to_string(),
                                        SparkWalletStatus::NeedsKey => "Needs Key".to_string(),
                                        SparkWalletStatus::NeedsApiKey => "Needs API Key".to_string(),
                                        SparkWalletStatus::Error(_) => "Error".to_string(),
                                        SparkWalletStatus::Uninitialized => "Standby".to_string(),
                                    };
                                    let key_source_label = match spark_key_source {
                                        SparkKeySource::UnifiedFundingKey => "24-Word Funding Key",
                                        SparkKeySource::StandaloneImported => "Imported Spark Key",
                                    };
                                    let ln_addr_for_pub = spark_ln_addr.clone();
                                    let is_lud16_synced = spark_ln_addr.is_some()
                                        && spark_published_lud16.as_deref() == spark_ln_addr.as_deref();
                                    rsx! {
                                        div { class: "rounded-xl border border-border/75 bg-card/90 p-3.5 space-y-3",
                                            div { class: "flex items-start justify-between gap-3",
                                                div { class: "flex items-start gap-2.5 min-w-0",
                                                    div { class: "w-8 h-8 rounded-lg bg-orange-500/12 border border-orange-500/25 flex items-center justify-center shrink-0",
                                                        BoltIcon { class: "w-4 h-4 text-orange-500" }
                                                    }
                                                    div { class: "min-w-0",
                                                        div { class: "flex flex-wrap items-center gap-2",
                                                            span { class: "text-sm font-semibold text-foreground",
                                                                "Spark Bitcoin Lightning"
                                                            }
                                                            span {
                                                                class: if spark_ready {
                                                                    "text-[11px] font-medium px-2 py-0.5 rounded-full bg-orange-500/12 text-orange-700 dark:text-orange-300"
                                                                } else {
                                                                    "text-[11px] font-medium px-2 py-0.5 rounded-full bg-muted text-muted-foreground"
                                                                },
                                                                "{spark_badge}"
                                                            }
                                                            span { class: "text-[10px] font-medium px-1.5 py-0.5 rounded bg-muted text-muted-foreground",
                                                                "{key_source_label}"
                                                            }
                                                        }
                                                        p { class: "text-xs text-muted-foreground mt-0.5",
                                                            "Self-custodial Bitcoin L2 & Lightning wallet with hosted Lightning Addresses and zero-fee Spark transfers."
                                                        }
                                                    }
                                                }
                                                label { class: "relative inline-flex items-center cursor-pointer shrink-0",
                                                    input {
                                                        r#type: "checkbox",
                                                        class: "sr-only peer",
                                                        checked: spark_on,
                                                        disabled: !payments.enabled,
                                                        onchange: move |evt| {
                                                            let on = evt.checked();
                                                            spawn(async move {
                                                                settings_store::toggle_payment_rail(rail_ids::SPARK, on).await;
                                                            });
                                                        },
                                                    }
                                                    div { class: "w-9 h-5 bg-muted rounded-full peer peer-checked:after:translate-x-full after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-background after:border after:border-border after:rounded-full after:h-4 after:w-4 after:transition-all peer-checked:bg-primary peer-disabled:opacity-50" }
                                                }
                                            }

                                            div { class: "flex flex-wrap items-center justify-between gap-2",
                                                div { class: "flex flex-wrap items-center gap-2 min-w-0",
                                                    if let Some(ref addr) = spark_ln_addr {
                                                        span { class: "text-xs font-mono text-foreground bg-muted/40 border border-border/70 px-2.5 py-1 rounded-lg truncate max-w-full",
                                                            "{addr}"
                                                        }
                                                        if is_lud16_synced {
                                                            span { class: "inline-flex items-center gap-1 text-[11px] font-medium px-2 py-0.5 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300",
                                                                CheckCircleIcon { class: "w-3 h-3" }
                                                                "Nostr Profile Synced"
                                                            }
                                                        } else {
                                                            button {
                                                                r#type: "button",
                                                                disabled: *spark_publish_busy.read(),
                                                                class: "px-2.5 py-1 rounded-lg text-xs font-medium bg-orange-600 hover:bg-orange-700 text-white disabled:opacity-50 transition cursor-pointer",
                                                                onclick: move |_| {
                                                                    let Some(target_addr) = ln_addr_for_pub.clone() else {
                                                                        return;
                                                                    };
                                                                    spark_publish_busy.set(true);
                                                                    spark_publish_status.set(None);
                                                                    spawn(async move {
                                                                        let res = crate::stores::spark::publish_lightning_address_to_nostr(&target_addr).await;
                                                                        spark_publish_status.set(Some(res));
                                                                        spark_publish_busy.set(false);
                                                                    });
                                                                },
                                                                if *spark_publish_busy.read() {
                                                                    "Publishing…"
                                                                } else {
                                                                    "Publish to Nostr Profile"
                                                                }
                                                            }
                                                        }
                                                    } else {
                                                        span { class: "text-xs text-muted-foreground",
                                                            "Open Spark Wallet to initialize or claim a Lightning Address."
                                                        }
                                                    }
                                                }

                                                Link {
                                                    to: Route::WalletHub {
                                                        asset: Some("btc".to_string()),
                                                        wallet: Some("spark".to_string()),
                                                        tab: None,
                                                        uri: None,
                                                    },
                                                    class: "shrink-0 inline-flex items-center gap-1 px-3 py-1.5 rounded-lg text-xs font-medium border border-border bg-background hover:bg-accent transition",
                                                    "Open Spark"
                                                    ExternalLinkIcon { class: "w-3.5 h-3.5" }
                                                }
                                            }

                                            if let Some(ref res) = *spark_publish_status.read() {
                                                match res {
                                                    Ok(addr) => rsx! {
                                                        p { class: "text-xs text-emerald-600 dark:text-emerald-400",
                                                            "Published {addr} to Nostr profile (kind:0 lud16 + NIP-A3)."
                                                        }
                                                    },
                                                    Err(err) => rsx! {
                                                        p { class: "text-xs text-destructive break-words", "{err}" }
                                                    },
                                                }
                                            }
                                        }
                                    }
                                }
                                #[cfg(not(feature = "spark"))]
                                {
                                    rsx! {}
                                }
                            }

                            // 1. Cashu eCash (Full / FOSS builds only)
                            {
                                #[cfg(feature = "cashu")]
                                {
                                    let direct_on = is_effective_rail(rail_ids::CASHU_DIRECT);
                                    let melt_on = is_effective_rail(rail_ids::CASHU_LIGHTNING);
                                    rsx! {
                                        div { class: "rounded-xl border border-border/75 bg-card/90 p-3.5 space-y-3",
                                            div { class: "flex items-center justify-between gap-3",
                                                div { class: "flex items-center gap-2.5 min-w-0",
                                                    div { class: "w-8 h-8 rounded-lg bg-emerald-500/12 border border-emerald-500/25 flex items-center justify-center shrink-0",
                                                        WalletIcon { class: "w-4 h-4 text-emerald-600 dark:text-emerald-400" }
                                                    }
                                                    div { class: "min-w-0",
                                                        div { class: "flex flex-wrap items-center gap-2",
                                                            span { class: "text-sm font-semibold text-foreground",
                                                                "Cashu eCash"
                                                            }
                                                            span { class: "text-[11px] font-medium px-2 py-0.5 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300",
                                                                "{format_cashu_badge(cashu_balance_sats, cashu_mint_count, hide_balances)}"
                                                            }
                                                        }
                                                        p { class: "text-xs text-muted-foreground",
                                                            "Built-in private Bitcoin ecash backed by your 24-word Funding Key (NUT-13 + NIP-60/61)."
                                                        }
                                                    }
                                                }
                                                Link {
                                                    to: Route::WalletHub {
                                                        asset: Some("btc".to_string()),
                                                        wallet: Some("cashu".to_string()),
                                                        tab: None,
                                                        uri: None,
                                                    },
                                                    class: "shrink-0 inline-flex items-center gap-1 px-3 py-1.5 rounded-lg text-xs font-medium border border-border bg-background hover:bg-accent transition",
                                                    "Open Cashu"
                                                    ExternalLinkIcon { class: "w-3.5 h-3.5" }
                                                }
                                            }

                                            div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2.5",
                                                RailToggleTile {
                                                    title: "Direct Cashu / P2PK",
                                                    subtitle: "Zero routing fees when merchants or nutzaps accept ecash.",
                                                    enabled: direct_on,
                                                    disabled: !payments.enabled,
                                                    on_toggle: move |on| {
                                                        spawn(async move {
                                                            settings_store::toggle_payment_rail(rail_ids::CASHU_DIRECT, on).await;
                                                        });
                                                    },
                                                }
                                                RailToggleTile {
                                                    title: "Cashu → Lightning (Melt)",
                                                    subtitle: "Pay any standard Lightning invoice directly from your Cashu mints.",
                                                    enabled: melt_on,
                                                    disabled: !payments.enabled,
                                                    on_toggle: move |on| {
                                                        spawn(async move {
                                                            settings_store::toggle_payment_rail(rail_ids::CASHU_LIGHTNING, on).await;
                                                        });
                                                    },
                                                }
                                            }
                                        }
                                    }
                                }
                                #[cfg(not(feature = "cashu"))]
                                {
                                    rsx! {}
                                }
                            }

                            // 2. Nostr Wallet Connect (NIP-47)
                            {
                                let nwc_on = is_effective_rail(rail_ids::NWC);
                                let is_connected = matches!(nwc_status, nwc_store::ConnectionStatus::Connected);
                                rsx! {
                                    div { class: "rounded-xl border border-border/75 bg-card/90 p-3.5 space-y-3",
                                        div { class: "flex items-start justify-between gap-3",
                                            div { class: "flex items-start gap-2.5 min-w-0",
                                                div { class: "w-8 h-8 rounded-lg bg-amber-500/12 border border-amber-500/25 flex items-center justify-center shrink-0",
                                                    BoltIcon { class: "w-4 h-4 text-amber-500" }
                                                }
                                                div { class: "min-w-0",
                                                    div { class: "flex flex-wrap items-center gap-2",
                                                        span { class: "text-sm font-semibold text-foreground",
                                                            "Nostr Wallet Connect (NIP-47)"
                                                        }
                                                        if is_connected {
                                                            span { class: "inline-flex items-center gap-1 text-[11px] font-medium px-2 py-0.5 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300",
                                                                CheckCircleIcon { class: "w-3 h-3" }
                                                                "{nwc_badge_text}"
                                                            }
                                                        } else {
                                                            span { class: "text-[11px] font-medium px-2 py-0.5 rounded-full bg-muted text-muted-foreground",
                                                                "Not connected"
                                                            }
                                                        }
                                                    }
                                                    p { class: "text-xs text-muted-foreground mt-0.5",
                                                        "Connect Alby, Coinos, Primal, Mutiny, Zeus, or your own Lightning node."
                                                    }
                                                }
                                            }
                                            label { class: "relative inline-flex items-center cursor-pointer shrink-0",
                                                input {
                                                    r#type: "checkbox",
                                                    class: "sr-only peer",
                                                    checked: nwc_on,
                                                    disabled: !payments.enabled,
                                                    onchange: move |evt| {
                                                        let on = evt.checked();
                                                        spawn(async move {
                                                            settings_store::toggle_payment_rail(rail_ids::NWC, on).await;
                                                        });
                                                    },
                                                }
                                                div { class: "w-9 h-5 bg-muted rounded-full peer peer-checked:after:translate-x-full after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-background after:border after:border-border after:rounded-full after:h-4 after:w-4 after:transition-all peer-checked:bg-primary peer-disabled:opacity-50" }
                                            }
                                        }

                                        div { class: "flex flex-wrap items-center gap-2",
                                            if is_connected {
                                                button {
                                                    r#type: "button",
                                                    class: if *show_nwc_pay.read() {
                                                        "px-3 py-1.5 text-xs font-semibold rounded-lg bg-primary text-primary-foreground transition cursor-pointer"
                                                    } else {
                                                        "px-3 py-1.5 text-xs font-medium rounded-lg border border-border bg-background hover:bg-accent transition cursor-pointer"
                                                    },
                                                    onclick: move |_| {
                                                        let next = !*show_nwc_pay.peek();
                                                        show_nwc_pay.set(next);
                                                        if next {
                                                            show_nwc_receive.set(false);
                                                        }
                                                    },
                                                    "Pay BOLT11"
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: if *show_nwc_receive.read() {
                                                        "px-3 py-1.5 text-xs font-semibold rounded-lg bg-primary text-primary-foreground transition cursor-pointer"
                                                    } else {
                                                        "px-3 py-1.5 text-xs font-medium rounded-lg border border-border bg-background hover:bg-accent transition cursor-pointer"
                                                    },
                                                    onclick: move |_| {
                                                        let next = !*show_nwc_receive.peek();
                                                        show_nwc_receive.set(next);
                                                        if next {
                                                            show_nwc_pay.set(false);
                                                        }
                                                    },
                                                    "Receive"
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: "px-3 py-1.5 text-xs font-medium rounded-lg border border-border bg-background hover:bg-accent transition cursor-pointer",
                                                    onclick: move |_| {
                                                        spawn(async move {
                                                            let _ = nwc_store::refresh_balance().await;
                                                        });
                                                    },
                                                    "Refresh Balance"
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: "px-3 py-1.5 text-xs font-medium rounded-lg border border-border bg-background hover:bg-accent transition cursor-pointer",
                                                    onclick: move |_| {
                                                        let next = !*show_txs.peek();
                                                        show_txs.set(next);
                                                        if next {
                                                            loading_txs.set(true);
                                                            txs_error.set(None);
                                                            spawn(async move {
                                                                match nwc_store::list_transactions(20, 0, false).await {
                                                                    Ok(list) => transactions.set(list),
                                                                    Err(e) => txs_error.set(Some(e)),
                                                                }
                                                                loading_txs.set(false);
                                                            });
                                                        }
                                                    },
                                                    if *show_txs.read() { "Hide History" } else { "Transactions" }
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: "px-3 py-1.5 text-xs font-medium rounded-lg bg-destructive/10 text-destructive hover:bg-destructive/20 transition cursor-pointer",
                                                    onclick: move |_| {
                                                        nwc_action_guard.bump();
                                                        show_nwc_pay.set(false);
                                                        show_nwc_receive.set(false);
                                                        show_txs.set(false);
                                                        nwc_pay_invoice_input.set(String::new());
                                                        nwc_pay_amount_input.set(String::new());
                                                        nwc_pay_error.set(None);
                                                        nwc_pay_success.set(None);
                                                        nwc_pay_ambiguous.set(None);
                                                        nwc_generated_invoice.set(None);
                                                        nwc_recv_error.set(None);
                                                        nwc_store::disconnect_nwc(false);
                                                    },
                                                    "Disconnect"
                                                }
                                            } else {
                                                button {
                                                    r#type: "button",
                                                    class: "px-3.5 py-1.5 text-xs font-semibold rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                                                    onclick: move |_| show_nwc_modal.set(true),
                                                    "Connect NWC Wallet"
                                                }
                                            }
                                        }

                                        if *show_nwc_pay.read() && is_connected {
                                            div { class: "mt-2 rounded-lg border border-border bg-background p-3 space-y-2.5",
                                                div { class: "text-xs font-semibold text-foreground",
                                                    "Pay BOLT11 Invoice via NWC"
                                                }
                                                textarea {
                                                    rows: "2",
                                                    aria_label: "BOLT11 Lightning invoice",
                                                    placeholder: "Paste lnbc1… invoice",
                                                    value: "{nwc_pay_invoice_input}",
                                                    disabled: *nwc_paying.read(),
                                                    class: "w-full rounded-lg border border-border bg-card px-3 py-2 text-xs font-mono text-foreground placeholder:text-muted-foreground/60 focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                                    oninput: move |evt| {
                                                        nwc_pay_invoice_input.set(evt.value());
                                                        nwc_pay_error.set(None);
                                                        nwc_pay_success.set(None);
                                                    },
                                                }
                                                if settings_nwc_invoice_is_amountless(&nwc_pay_invoice_input.read()) {
                                                    div { class: "space-y-1",
                                                        label { class: "text-[11px] font-medium text-muted-foreground",
                                                            "Amount (sats) — required for amountless BOLT11"
                                                        }
                                                        input {
                                                            r#type: "number",
                                                            min: "1",
                                                            placeholder: "e.g. 1000",
                                                            value: "{nwc_pay_amount_input}",
                                                            disabled: *nwc_paying.read(),
                                                            class: "w-full rounded-lg border border-border bg-card px-3 py-1.5 text-xs font-mono text-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                                            oninput: move |evt| {
                                                                nwc_pay_amount_input.set(evt.value());
                                                                nwc_pay_error.set(None);
                                                            },
                                                        }
                                                    }
                                                }
                                                if let Some(ref warn) = *nwc_pay_ambiguous.read() {
                                                    div { class: "rounded-lg border border-amber-500/35 bg-amber-500/10 p-2.5 text-xs text-amber-700 dark:text-amber-300 space-y-1.5",
                                                        p { "{warn}" }
                                                        button {
                                                            r#type: "button",
                                                            class: "px-2.5 py-1 rounded border border-amber-500/40 hover:bg-amber-500/20 font-medium cursor-pointer",
                                                            onclick: move |_| nwc_pay_ambiguous.set(None),
                                                            "I Checked My Wallet — Unlock"
                                                        }
                                                    }
                                                }
                                                if let Some(ref err) = *nwc_pay_error.read() {
                                                    p { class: "text-xs text-destructive", "{err}" }
                                                }
                                                if let Some(ref ok) = *nwc_pay_success.read() {
                                                    p { class: "text-xs text-emerald-600 dark:text-emerald-400", "{ok}" }
                                                }
                                                button {
                                                    r#type: "button",
                                                    disabled: *nwc_paying.read()
                                                        || nwc_pay_ambiguous.read().is_some()
                                                        || nwc_pay_invoice_input.read().trim().is_empty(),
                                                    class: "px-3.5 py-1.5 text-xs font-semibold rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer disabled:opacity-50",
                                                    onclick: move |_| {
                                                        if *nwc_paying.peek() || nwc_pay_ambiguous.peek().is_some() {
                                                            return;
                                                        }
                                                        let raw = nwc_pay_invoice_input.peek().clone();
                                                        let amt = nwc_pay_amount_input.peek().clone();
                                                        let validated = match validate_settings_nwc_bolt11(&raw, &amt) {
                                                            Ok(v) => v,
                                                            Err(e) => {
                                                                nwc_pay_error.set(Some(e));
                                                                return;
                                                            }
                                                        };
                                                        let paid_sats = validated.sats;
                                                        let stamp = nwc_action_guard.bump();
                                                        nwc_paying.set(true);
                                                        nwc_pay_error.set(None);
                                                        nwc_pay_success.set(None);
                                                        spawn(async move {
                                                            let outcome = pay_settings_nwc_bolt11(validated).await;
                                                            if nwc_action_guard.is_stale(stamp) {
                                                                return;
                                                            }
                                                            match outcome {
                                                                nwc_store::NwcPayOutcome::Paid { .. } => {
                                                                    nwc_pay_success.set(Some(format!(
                                                                        "Paid {} via NWC!",
                                                                        format_sats_exact(paid_sats)
                                                                    )));
                                                                    nwc_pay_invoice_input.set(String::new());
                                                                    nwc_pay_amount_input.set(String::new());
                                                                }
                                                                nwc_store::NwcPayOutcome::Ambiguous(reason) => {
                                                                    nwc_pay_ambiguous.set(Some(reason));
                                                                }
                                                                nwc_store::NwcPayOutcome::Failed(reason) => {
                                                                    nwc_pay_error.set(Some(reason));
                                                                }
                                                            }
                                                            nwc_paying.set(false);
                                                        });
                                                    },
                                                    if *nwc_paying.read() { "Paying…" } else { "Pay Invoice" }
                                                }
                                            }
                                        }

                                        if *show_nwc_receive.read() && is_connected {
                                            div { class: "mt-2 rounded-lg border border-border bg-background p-3 space-y-2.5",
                                                div { class: "text-xs font-semibold text-foreground",
                                                    "Receive via NWC (Create BOLT11 Invoice)"
                                                }
                                                div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2",
                                                    input {
                                                        r#type: "number",
                                                        min: "1",
                                                        aria_label: "Receive amount in satoshis",
                                                        placeholder: "Amount (sats)",
                                                        value: "{nwc_recv_amount_input}",
                                                        disabled: *nwc_creating_invoice.read(),
                                                        class: "rounded-lg border border-border bg-card px-3 py-1.5 text-xs font-mono text-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                                        oninput: move |evt| {
                                                            nwc_recv_amount_input.set(evt.value());
                                                            nwc_recv_error.set(None);
                                                        },
                                                    }
                                                    input {
                                                        r#type: "text",
                                                        aria_label: "Invoice memo (optional)",
                                                        placeholder: "Memo (optional)",
                                                        value: "{nwc_recv_memo_input}",
                                                        disabled: *nwc_creating_invoice.read(),
                                                        class: "rounded-lg border border-border bg-card px-3 py-1.5 text-xs text-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                                        oninput: move |evt| nwc_recv_memo_input.set(evt.value()),
                                                    }
                                                }
                                                if let Some(ref err) = *nwc_recv_error.read() {
                                                    p { class: "text-xs text-destructive", "{err}" }
                                                }
                                                button {
                                                    r#type: "button",
                                                    disabled: *nwc_creating_invoice.read()
                                                        || nwc_recv_amount_input.read().trim().is_empty(),
                                                    class: "px-3.5 py-1.5 text-xs font-semibold rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer disabled:opacity-50",
                                                    onclick: move |_| {
                                                        if *nwc_creating_invoice.peek() {
                                                            return;
                                                        }
                                                        let Some(sats) = nwc_recv_amount_input
                                                            .peek()
                                                            .trim()
                                                            .parse::<u64>()
                                                            .ok()
                                                            .filter(|&s| s > 0)
                                                        else {
                                                            nwc_recv_error.set(Some("Enter a positive satoshi amount.".to_string()));
                                                            return;
                                                        };
                                                        let Some(msats) = sats.checked_mul(1000) else {
                                                            nwc_recv_error.set(Some("Amount is too large.".to_string()));
                                                            return;
                                                        };
                                                        let memo = nwc_recv_memo_input.peek().trim().to_string();
                                                        let memo_opt = (!memo.is_empty()).then_some(memo);
                                                        let stamp = nwc_action_guard.bump();
                                                        nwc_creating_invoice.set(true);
                                                        nwc_recv_error.set(None);
                                                        nwc_generated_invoice.set(None);
                                                        spawn(async move {
                                                            match nwc_store::make_invoice(msats, memo_opt, Some(3600)).await {
                                                                Ok(resp) => {
                                                                    if !nwc_action_guard.is_stale(stamp) {
                                                                        nwc_generated_invoice.set(Some(resp.invoice));
                                                                    }
                                                                }
                                                                Err(e) => {
                                                                    if !nwc_action_guard.is_stale(stamp) {
                                                                        nwc_recv_error.set(Some(e));
                                                                    }
                                                                }
                                                            }
                                                            if !nwc_action_guard.is_stale(stamp) {
                                                                nwc_creating_invoice.set(false);
                                                            }
                                                        });
                                                    },
                                                    if *nwc_creating_invoice.read() { "Creating Invoice…" } else { "Create Invoice" }
                                                }
                                                if let Some(ref inv) = *nwc_generated_invoice.read() {
                                                    div { class: "pt-2 border-t border-border/60 flex flex-col items-center gap-2",
                                                        div { class: "bg-white p-2.5 rounded-xl",
                                                            QrCodeSvg {
                                                                value: inv.clone(),
                                                                label: "NWC Receive BOLT11 Invoice QR".to_string(),
                                                                class: "w-44 h-44".to_string(),
                                                            }
                                                        }
                                                        p { class: "w-full text-[11px] font-mono text-muted-foreground break-all bg-card border border-border rounded-lg p-2",
                                                            "{inv}"
                                                        }
                                                        CopyButton {
                                                            value: inv.clone(),
                                                            label: Some("Copy Invoice".to_string()),
                                                        }
                                                    }
                                                }
                                            }
                                        }

                                        if *show_txs.read() && is_connected {
                                            div { class: "mt-2 rounded-lg border border-border bg-background p-3 space-y-2",
                                                if *loading_txs.read() {
                                                    p { class: "text-xs text-muted-foreground", "Loading NWC transactions..." }
                                                } else if let Some(ref err) = *txs_error.read() {
                                                    p { class: "text-xs text-destructive", "Could not load transactions: {err}" }
                                                } else if transactions.read().is_empty() {
                                                    p { class: "text-xs text-muted-foreground", "No recent transactions." }
                                                } else {
                                                    div { class: "max-h-52 overflow-y-auto scrollbar-styled divide-y divide-border/60",
                                                        for tx in transactions.read().iter() {
                                                            {
                                                                let is_in = matches!(
                                                                    tx.transaction_type,
                                                                    Some(nwc::prelude::TransactionType::Incoming)
                                                                );
                                                                let sats = tx.amount / 1000;
                                                                let amount_text = format_nwc_tx_amount(is_in, sats, hide_balances);
                                                                let color = if is_in {
                                                                    "text-emerald-600 dark:text-emerald-400"
                                                                } else {
                                                                    "text-amber-600 dark:text-amber-400"
                                                                };
                                                                let desc = tx
                                                                    .description
                                                                    .as_deref()
                                                                    .filter(|d| !d.trim().is_empty())
                                                                    .unwrap_or(if is_in { "Incoming" } else { "Outgoing" });
                                                                rsx! {
                                                                    div {
                                                                        key: "{tx.payment_hash}",
                                                                        class: "py-2 flex items-center justify-between gap-2 text-xs",
                                                                        span { class: "truncate text-foreground", "{desc}" }
                                                                        span { class: "font-mono font-semibold shrink-0 {color}",
                                                                            "{amount_text}"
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
                            }

                            // 2b. CLINK Debits (`ndebit1…`, FOSS builds only)
                            {
                                #[cfg(any(
                                    feature = "cashu",
                                    feature = "scruple",
                                    feature = "bch",
                                    feature = "btc",
                                    feature = "spark"
                                ))]
                                {
                                    let clink_on = is_effective_rail(rail_ids::CLINK_DEBIT);
                                    let active_clink = crate::stores::clink_store::active_debit_entry_tracked();
                                    rsx! {
                                        div { class: "rounded-xl border border-border/75 bg-card/90 p-3.5 space-y-3",
                                            div { class: "flex flex-wrap items-center justify-between gap-3",
                                                div { class: "flex items-center gap-2.5 min-w-0",
                                                    div { class: "w-8 h-8 rounded-lg bg-orange-500/12 border border-orange-500/25 flex items-center justify-center shrink-0",
                                                        BoltIcon { class: "w-4 h-4 text-orange-500" }
                                                    }
                                                    div { class: "min-w-0",
                                                        div { class: "flex flex-wrap items-center gap-2",
                                                            span { class: "text-sm font-semibold text-foreground",
                                                                "CLINK Debits (ndebit1…)"
                                                            }
                                                            if let Some(ref entry) = active_clink {
                                                                span { class: "text-[11px] font-medium px-2 py-0.5 rounded-full bg-orange-500/12 text-orange-700 dark:text-orange-300",
                                                                    "{entry.alias} · Spend-only"
                                                                }
                                                            } else {
                                                                span { class: "text-[11px] font-medium px-2 py-0.5 rounded-full bg-muted text-muted-foreground",
                                                                    "Not connected"
                                                                }
                                                            }
                                                        }
                                                        p { class: "text-xs text-muted-foreground",
                                                            "Spend-only remote Lightning debit wallet with recurring budgets & CLINK Offers."
                                                        }
                                                    }
                                                }
                                                div { class: "flex items-center gap-2 shrink-0",
                                                    Link {
                                                        to: Route::WalletHub {
                                                            asset: Some("btc".to_string()),
                                                            wallet: Some("clink".to_string()),
                                                            tab: None,
                                                            uri: None,
                                                        },
                                                        class: "inline-flex items-center gap-1 px-3 py-1.5 rounded-lg text-xs font-medium border border-border bg-background hover:bg-accent transition",
                                                        "Manage in Wallet"
                                                        ExternalLinkIcon { class: "w-3.5 h-3.5" }
                                                    }
                                                }
                                            }
                                            RailToggleTile {
                                                title: "Use CLINK Debit for Zaps & Checkout",
                                                subtitle: "Allow your active ndebit1… connection as an instant Bitcoin Lightning rail.",
                                                enabled: clink_on,
                                                disabled: !payments.enabled,
                                                on_toggle: move |on| {
                                                    spawn(async move {
                                                        settings_store::toggle_payment_rail(rail_ids::CLINK_DEBIT, on).await;
                                                    });
                                                },
                                            }
                                        }
                                    }
                                }
                                #[cfg(not(any(
                                    feature = "cashu",
                                    feature = "scruple",
                                    feature = "bch",
                                    feature = "btc",
                                    feature = "spark"
                                )))]
                                {
                                    rsx! {}
                                }
                            }

                            // 3. WebLN (web builds only) + External Wallet (QR / Copy)
                            div {
                                class: if cfg!(feature = "web") {
                                    "grid grid-cols-1 sm:grid-cols-2 gap-2.5"
                                } else {
                                    "grid grid-cols-1 gap-2.5"
                                },
                                {
                                    #[cfg(feature = "web")]
                                    {
                                        rsx! {
                                            RailToggleTile {
                                                title: "WebLN Browser Extension",
                                                subtitle: if has_webln {
                                                    "Browser WebLN extension detected and ready."
                                                } else {
                                                    "Pay Lightning invoices via an installed WebLN browser extension."
                                                },
                                                enabled: is_effective_rail(rail_ids::WEBLN),
                                                disabled: !payments.enabled,
                                                on_toggle: move |on| {
                                                    spawn(async move {
                                                        settings_store::toggle_payment_rail(rail_ids::WEBLN, on).await;
                                                    });
                                                },
                                            }
                                        }
                                    }
                                    #[cfg(not(feature = "web"))]
                                    {
                                        rsx! {}
                                    }
                                }
                                RailToggleTile {
                                    title: "External Wallet (QR / Copy)",
                                    subtitle: if cfg!(feature = "external_payment_uris") {
                                        "Scan a QR code, copy a BOLT11 invoice, or hand off to an installed wallet app."
                                    } else {
                                        "Scan a QR code or copy a BOLT11 invoice manually."
                                    },
                                    enabled: is_effective_rail(rail_ids::EXTERNAL_QR),
                                    disabled: !payments.enabled,
                                    on_toggle: move |on| {
                                        spawn(async move {
                                            settings_store::toggle_payment_rail(rail_ids::EXTERNAL_QR, on).await;
                                        });
                                    },
                                }
                            }

                            // 4. Per-Asset Bitcoin Provider Priority
                            if payments.enabled && btc_rails.len() >= 2 {
                                RailPriorityList {
                                    title: "Bitcoin Provider Priority",
                                    subtitle: "First ready Bitcoin provider is pre-selected for zaps and Marketplace checkout.",
                                    rails: btc_rails.clone(),
                                }
                            }
                        }
                    }

                    // ── Asset Container B: Scruple (XSL / ℈) (Opt-in; omitted on Play Store) ──
                    {
                        #[cfg(feature = "scruple")]
                        {
                            let ecash_on = is_effective_rail(rail_ids::SCRUPLE_ECASH);
                            let onchain_on = is_effective_rail(rail_ids::SCRUPLE_ONCHAIN);
                            rsx! {
                                div { class: "rounded-xl border border-border/80 bg-muted/15 p-4 space-y-3.5",
                                    div { class: "flex items-start justify-between gap-3",
                                        div { class: "flex items-start gap-2.5 min-w-0",
                                            div { class: "w-10 h-10 rounded-xl bg-teal-500/12 border border-teal-500/25 flex items-center justify-center shrink-0",
                                                ScrupleIcon { class: "w-5 h-5 text-teal-600 dark:text-teal-400" }
                                            }
                                            div { class: "min-w-0",
                                                div { class: "flex flex-wrap items-center gap-2",
                                                    h3 { class: "text-sm font-bold text-foreground",
                                                        "Scruple"
                                                    }
                                                    span { class: "text-[11px] font-medium px-2 py-0.5 rounded-full bg-teal-500/12 text-teal-700 dark:text-teal-300",
                                                        "XSL · ℈"
                                                    }
                                                    span { class: "text-[11px] font-medium px-2 py-0.5 rounded-full bg-muted text-muted-foreground",
                                                        "{format_scruple_badge(scruple_total_grains, scruple_fed_count, hide_balances)}"
                                                    }
                                                }
                                                p { class: "text-xs text-muted-foreground mt-0.5",
                                                    "Opt-in post-quantum currency with SIP-0002 private eCash and SQIsign L1 on-chain, powered by your 24-word Funding Key."
                                                }
                                            }
                                        }
                                        div { class: "flex items-center gap-2.5 shrink-0",
                                            Link {
                                                to: Route::WalletHub {
                                                    asset: Some("xsl".to_string()),
                                                    wallet: None,
                                                    tab: None,
                                                    uri: None,
                                                },
                                                class: "inline-flex items-center gap-1 px-3 py-1.5 rounded-lg text-xs font-medium border border-border bg-background hover:bg-accent transition",
                                                "Open Scruple"
                                                ExternalLinkIcon { class: "w-3.5 h-3.5" }
                                            }
                                            label { class: "relative inline-flex items-center cursor-pointer",
                                                input {
                                                    r#type: "checkbox",
                                                    class: "sr-only peer",
                                                    checked: payments.enabled && scruple_enabled,
                                                    disabled: !payments.enabled,
                                                    onchange: move |evt| {
                                                        let next = evt.checked();
                                                        if !next {
                                                            asset_rail_memory
                                                                .write()
                                                                .insert(PaymentAssetKind::ScrupleGrains, scruple_rails_for_toggle.clone());
                                                            spawn(async move {
                                                                settings_store::toggle_payment_asset(
                                                                    PaymentAssetKind::ScrupleGrains,
                                                                    false,
                                                                    None,
                                                                )
                                                                .await;
                                                            });
                                                        } else {
                                                            let saved = asset_rail_memory
                                                                .peek()
                                                                .get(&PaymentAssetKind::ScrupleGrains)
                                                                .cloned();
                                                            spawn(async move {
                                                                settings_store::toggle_payment_asset(
                                                                    PaymentAssetKind::ScrupleGrains,
                                                                    true,
                                                                    saved,
                                                                )
                                                                .await;
                                                            });
                                                        }
                                                    },
                                                }
                                                div { class: "w-10 h-5 bg-muted rounded-full peer peer-checked:after:translate-x-full after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-background after:border after:border-border after:rounded-full after:h-4 after:w-4 after:transition-all peer-checked:bg-primary peer-disabled:opacity-50" }
                                            }
                                        }
                                    }

                                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2.5",
                                        RailToggleTile {
                                            title: "Scruple eCash (SIP-0002)",
                                            subtitle: "Instant private tips (kind:9322) & Marketplace checkout via STARK notes.",
                                            enabled: ecash_on,
                                            disabled: !payments.enabled,
                                            on_toggle: move |on| {
                                                spawn(async move {
                                                    settings_store::toggle_payment_rail(rail_ids::SCRUPLE_ECASH, on).await;
                                                });
                                            },
                                        }
                                        RailToggleTile {
                                            title: "Scruple On-Chain (L1)",
                                            subtitle: "Self-custodial SQIsign UTXO payments with Ownership-Proven FSS-RBF.",
                                            enabled: onchain_on,
                                            disabled: !payments.enabled,
                                            on_toggle: move |on| {
                                                spawn(async move {
                                                    settings_store::toggle_payment_rail(rail_ids::SCRUPLE_ONCHAIN, on).await;
                                                });
                                            },
                                        }
                                    }

                                    if payments.enabled && scruple_rails.len() >= 2 {
                                        RailPriorityList {
                                            title: "Scruple Provider Priority",
                                            subtitle: "First ready Scruple provider is pre-selected for tips and checkout.",
                                            rails: scruple_rails.clone(),
                                        }
                                    }

                                    // Profile Scruple Tip Readiness Bar (NIP-A3 kind:10133 + kind:10022)
                                    {
                                        let has_signer = *crate::stores::nostr_client::HAS_SIGNER.read();
                                        let scruple_synced = scruple_published_l1.is_some()
                                            && (scruple_has_10022 || scruple_fed_count == 0);
                                        let l1_for_pub = scruple_l1_addr.clone();
                                        let has_feds = scruple_fed_count > 0;
                                        rsx! {
                                            div { class: "rounded-xl border border-border/70 bg-background/70 px-3.5 py-2.5 flex flex-wrap items-center justify-between gap-2.5",
                                                div { class: "min-w-0 space-y-0.5",
                                                    div { class: "flex items-center gap-1.5",
                                                        span { class: "text-xs font-semibold text-foreground",
                                                            "Profile Scruple Tip Readiness"
                                                        }
                                                        if scruple_synced {
                                                            span { class: "text-[10px] font-semibold px-1.5 py-0.5 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300",
                                                                "Synced"
                                                            }
                                                        } else {
                                                            span { class: "text-[10px] font-semibold px-1.5 py-0.5 rounded-full bg-amber-500/12 text-amber-700 dark:text-amber-300",
                                                                "Not published"
                                                            }
                                                        }
                                                    }
                                                    if let Some(ref pub_l1) = scruple_published_l1 {
                                                        p { class: "text-[11px] font-mono text-muted-foreground truncate",
                                                            "{pub_l1}"
                                                        }
                                                    } else {
                                                        p { class: "text-[11px] text-muted-foreground",
                                                            "Publish your Scruple L1 address via NIP-A3 (kind:10133) and instant eCash tip config (kind:10022)."
                                                        }
                                                    }
                                                }
                                                if has_signer {
                                                    button {
                                                        r#type: "button",
                                                        disabled: *scruple_publish_busy.read() || (l1_for_pub.is_none() && !has_feds),
                                                        class: "px-3 py-1.5 rounded-lg text-xs font-semibold border border-teal-500/35 bg-teal-500/10 text-teal-700 dark:text-teal-300 hover:bg-teal-500/20 disabled:opacity-50 transition cursor-pointer shrink-0",
                                                        onclick: move |_| {
                                                            let pub_l1 = l1_for_pub.is_some();
                                                            let pub_ecash = has_feds;
                                                            if !pub_l1 && !pub_ecash {
                                                                scruple_publish_status.set(Some(Err(
                                                                    "Open Wallet → Scruple first to initialize your wallet.".to_string(),
                                                                )));
                                                                return;
                                                            }
                                                            scruple_publish_busy.set(true);
                                                            scruple_publish_status.set(None);
                                                            spawn(async move {
                                                                match crate::stores::scruple::publish_my_scruple_profile(pub_l1, pub_ecash, None).await {
                                                                    Ok(res) => {
                                                                        let mut parts = Vec::new();
                                                                        if res.l1_nipa3_address.is_some() {
                                                                            parts.push("NIP-A3 L1 (kind:10133)");
                                                                        }
                                                                        if res.ecash_10022_mints.is_some() {
                                                                            parts.push("eCash Tips (kind:10022)");
                                                                        }
                                                                        scruple_publish_status.set(Some(Ok(format!(
                                                                            "Published {} to Nostr profile.",
                                                                            parts.join(" + ")
                                                                        ))));
                                                                    }
                                                                    Err(e) => scruple_publish_status.set(Some(Err(e))),
                                                                }
                                                                scruple_publish_busy.set(false);
                                                            });
                                                        },
                                                        if *scruple_publish_busy.read() {
                                                            "Publishing..."
                                                        } else if scruple_synced {
                                                            "Re-sync Profile"
                                                        } else {
                                                            "Publish Scruple Profile"
                                                        }
                                                    }
                                                }
                                            }
                                            if let Some(ref res) = *scruple_publish_status.read() {
                                                match res {
                                                    Ok(msg) => rsx! {
                                                        p { class: "text-[11px] text-emerald-600 dark:text-emerald-400",
                                                            "{msg}"
                                                        }
                                                    },
                                                    Err(err) => rsx! {
                                                        p { class: "text-[11px] text-destructive",
                                                            "{err}"
                                                        }
                                                    },
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        #[cfg(not(feature = "scruple"))]
                        {
                            rsx! {}
                        }
                    }

                    // ── Asset Container C: Bitcoin Cash (BCH / sats) (Opt-in; omitted on Play Store) ──
                    {
                        #[cfg(feature = "bch")]
                        {
                            let bch_onchain_on = is_effective_rail(rail_ids::BCH_ONCHAIN);
                            let recv_for_publish = bch_receive_addr.clone();
                            let published_for_view = bch_published_addr.clone();
                            let has_signer = *crate::stores::nostr_client::HAS_SIGNER.read();
                            let balance_badge = format_bch_badge(
                                bch_spendable_sats,
                                bch_fiat_text.as_deref(),
                                bch_utxo_count,
                                hide_balances,
                            );
                            rsx! {
                                div { class: "rounded-xl border border-border/80 bg-muted/15 p-4 space-y-3.5",
                                    div { class: "flex items-start justify-between gap-3",
                                        div { class: "flex items-start gap-2.5 min-w-0",
                                            div { class: "w-10 h-10 rounded-xl bg-emerald-500/12 border border-emerald-500/25 flex items-center justify-center shrink-0",
                                                BchIcon { class: "w-5 h-5 text-emerald-600 dark:text-emerald-400" }
                                            }
                                            div { class: "min-w-0",
                                                div { class: "flex flex-wrap items-center gap-2",
                                                    h3 { class: "text-sm font-bold text-foreground",
                                                        "Bitcoin Cash"
                                                    }
                                                    span { class: "text-[11px] font-medium px-2 py-0.5 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300",
                                                        "BCH · sats"
                                                    }
                                                    span { class: "text-[11px] font-medium px-2 py-0.5 rounded-full bg-muted text-muted-foreground",
                                                        "{balance_badge}"
                                                    }
                                                }
                                                p { class: "text-xs text-muted-foreground mt-0.5",
                                                    "Opt-in self-custodial BIP-44 L1 Bitcoin Cash wallet for sub-cent Nostr tips (NBIP-05) and Marketplace checkout."
                                                }
                                            }
                                        }
                                        div { class: "flex items-center gap-2.5 shrink-0",
                                            Link {
                                                to: Route::WalletHub {
                                                    asset: Some("bch".to_string()),
                                                    wallet: None,
                                                    tab: None,
                                                    uri: None,
                                                },
                                                class: "inline-flex items-center gap-1 px-3 py-1.5 rounded-lg text-xs font-medium border border-border bg-background hover:bg-accent transition",
                                                "Open BCH Wallet"
                                                ExternalLinkIcon { class: "w-3.5 h-3.5" }
                                            }
                                            label { class: "relative inline-flex items-center cursor-pointer",
                                                input {
                                                    r#type: "checkbox",
                                                    class: "sr-only peer",
                                                    checked: payments.enabled && bch_enabled,
                                                    disabled: !payments.enabled,
                                                    onchange: move |evt| {
                                                        let next = evt.checked();
                                                        if !next {
                                                            asset_rail_memory
                                                                .write()
                                                                .insert(PaymentAssetKind::BchSats, bch_rails_for_toggle.clone());
                                                            spawn(async move {
                                                                settings_store::toggle_payment_asset(
                                                                    PaymentAssetKind::BchSats,
                                                                    false,
                                                                    None,
                                                                )
                                                                .await;
                                                            });
                                                        } else {
                                                            let saved = asset_rail_memory
                                                                .peek()
                                                                .get(&PaymentAssetKind::BchSats)
                                                                .cloned();
                                                            spawn(async move {
                                                                settings_store::toggle_payment_asset(
                                                                    PaymentAssetKind::BchSats,
                                                                    true,
                                                                    saved,
                                                                )
                                                                .await;
                                                            });
                                                        }
                                                    },
                                                }
                                                div { class: "w-10 h-5 bg-muted rounded-full peer peer-checked:after:translate-x-full after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-background after:border after:border-border after:rounded-full after:h-4 after:w-4 after:transition-all peer-checked:bg-primary peer-disabled:opacity-50" }
                                            }
                                        }
                                    }

                                    div { class: "grid grid-cols-1 gap-2.5",
                                        RailToggleTile {
                                            title: "Bitcoin Cash On-Chain (L1)",
                                            subtitle: "Self-custodial BIP-44 P2PKH wallet powered by your Funding Key with 0-conf DSProof & SPV verification.",
                                            enabled: bch_onchain_on,
                                            disabled: !payments.enabled,
                                            on_toggle: move |on| {
                                                spawn(async move {
                                                    settings_store::toggle_payment_rail(rail_ids::BCH_ONCHAIN, on).await;
                                                });
                                            },
                                        }
                                    }

                                    // Profile BCH Tip Readiness Bar
                                    div { class: "rounded-xl border border-border/70 bg-background/70 px-3.5 py-2.5 flex flex-wrap items-center justify-between gap-2.5",
                                        div { class: "min-w-0 space-y-0.5",
                                            div { class: "flex items-center gap-1.5",
                                                span { class: "text-xs font-semibold text-foreground",
                                                    "Profile BCH Tip Readiness"
                                                }
                                                if published_for_view.is_some() {
                                                    span { class: "text-[10px] font-semibold px-1.5 py-0.5 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300",
                                                        "Synced"
                                                    }
                                                } else {
                                                    span { class: "text-[10px] font-semibold px-1.5 py-0.5 rounded-full bg-amber-500/12 text-amber-700 dark:text-amber-300",
                                                        "Not published"
                                                    }
                                                }
                                            }
                                            if let Some(ref pub_addr) = published_for_view {
                                                p { class: "text-[11px] font-mono text-muted-foreground truncate",
                                                    "{pub_addr}"
                                                }
                                            } else {
                                                p { class: "text-[11px] text-muted-foreground",
                                                    "Publish your CashAddr to NIP-A3 (kind:10133) + legacy kind:30078 & kind:0 so anyone can tip you in BCH."
                                                }
                                            }
                                        }
                                        if has_signer {
                                            button {
                                                r#type: "button",
                                                disabled: *bch_publish_busy.read(),
                                                class: "px-3 py-1.5 rounded-lg text-xs font-semibold border border-emerald-500/35 bg-emerald-500/10 text-emerald-700 dark:text-emerald-300 hover:bg-emerald-500/20 disabled:opacity-50 transition cursor-pointer shrink-0",
                                                onclick: move |_| {
                                                    let addr_opt = recv_for_publish.clone().or_else(|| {
                                                        onboarding::load_funds_mnemonic().and_then(|phrase| {
                                                            nostrblue_protocol::bch_types::derive_first_receive_address(
                                                                &phrase,
                                                                nostrblue_protocol::bch_types::BchNetwork::Mainnet,
                                                            )
                                                            .ok()
                                                        })
                                                    });
                                                    let Some(addr) = addr_opt else {
                                                        bch_publish_status.set(Some(Err(
                                                            "Set up your Funding Key or open Wallet → Bitcoin Cash first to derive a receive address.".to_string(),
                                                        )));
                                                        return;
                                                    };
                                                    bch_publish_busy.set(true);
                                                    bch_publish_status.set(None);
                                                    spawn(async move {
                                                        let res = crate::stores::bch::publish_my_bch_address(&addr, None).await;
                                                        bch_publish_status.set(Some(res));
                                                        bch_publish_busy.set(false);
                                                    });
                                                },
                                                if *bch_publish_busy.read() {
                                                    "Publishing..."
                                                } else if published_for_view.is_some() {
                                                    "Re-sync Address"
                                                } else {
                                                    "Publish BCH Address"
                                                }
                                            }
                                        }
                                    }
                                    if let Some(ref res) = *bch_publish_status.read() {
                                        match res {
                                            Ok(published) => rsx! {
                                                p { class: "text-[11px] text-emerald-600 dark:text-emerald-400 font-mono truncate",
                                                    "Published {published}"
                                                }
                                            },
                                            Err(err) => rsx! {
                                                p { class: "text-[11px] text-destructive",
                                                    "{err}"
                                                }
                                            },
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
                }

                // ── 3. Zaps & Quick-Zap ──
                {
                    let sanitized_presets = quick_zap::sanitize_zap_presets(&payments.zap_preset_amounts);
                    let first_preset = sanitized_presets
                        .first()
                        .copied()
                        .unwrap_or(quick_zap::DEFAULT_ZAP_PRESETS[0]);
                    let active_vis = payments.default_zap_visibility;
                    let active_vis_desc = match active_vis {
                        ZapVisibility::Public => "Everyone can see your identity and message.",
                        ZapVisibility::Anonymous => "Your identity is hidden from everyone.",
                        ZapVisibility::Private => {
                            "Only the recipient can decrypt your identity and message (DIP-03)."
                        }
                        ZapVisibility::NonZap => {
                            "Plain Lightning payment with no public or private Nostr receipt (best for DM tips)."
                        }
                    };
                    rsx! {
                        section { class: "rounded-2xl border border-border bg-card p-5 space-y-5",
                            div { class: "flex items-start justify-between gap-3",
                                div { class: "flex items-start gap-2.5 min-w-0",
                                    div { class: "w-9 h-9 rounded-xl bg-amber-500/12 border border-amber-500/25 flex items-center justify-center shrink-0",
                                        BoltIcon { class: "w-4.5 h-4.5 text-amber-500" }
                                    }
                                    div { class: "space-y-0.5 min-w-0",
                                        div { class: "flex flex-wrap items-center gap-2",
                                            h2 { class: "text-base font-semibold text-foreground",
                                                "Zaps & Quick-Zap"
                                            }
                                            span {
                                                class: if payments.enabled && payments.quick_zap_enabled {
                                                    "text-[11px] font-medium px-2 py-0.5 rounded-full bg-amber-500/12 text-amber-700 dark:text-amber-300"
                                                } else {
                                                    "text-[11px] font-medium px-2 py-0.5 rounded-full bg-muted text-muted-foreground"
                                                },
                                                if payments.enabled && payments.quick_zap_enabled {
                                                    "1-Tap · {first_preset} sats"
                                                } else {
                                                    "Dialog mode"
                                                }
                                            }
                                        }
                                        p { class: "text-xs text-muted-foreground",
                                            "Configure 1-tap Quick-Zap, default zap privacy, and custom satoshi presets (synced encrypted across devices)."
                                        }
                                    }
                                }
                            }

                            // 1-Tap Quick-Zap Toggle
                            div { class: "flex items-start justify-between gap-4 border-t border-border/60 pt-4",
                                div { class: "space-y-0.5",
                                    span { class: "text-sm font-medium text-foreground block",
                                        "1-Tap Quick-Zap"
                                    }
                                    span { class: "text-xs text-muted-foreground leading-relaxed block",
                                        "Tap the zap icon once to send {first_preset} sats immediately via your top ready automated wallet (falls back to the Zap dialog if none is ready). Right-click, long-press, or tap the chevron for presets."
                                    }
                                }
                                label { class: "relative inline-flex items-center cursor-pointer shrink-0 mt-0.5",
                                    input {
                                        r#type: "checkbox",
                                        class: "sr-only peer",
                                        checked: payments.quick_zap_enabled,
                                        disabled: !payments.enabled,
                                        onchange: move |evt| {
                                            let next = evt.checked();
                                            spawn(async move {
                                                let mut prefs = settings_store::SETTINGS.peek().payments.clone();
                                                prefs.quick_zap_enabled = next;
                                                settings_store::update_payment_preferences(prefs).await;
                                            });
                                        },
                                    }
                                    div { class: "w-10 h-5 bg-muted rounded-full peer peer-checked:after:translate-x-full after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-background after:border after:border-border after:rounded-full after:h-4 after:w-4 after:transition-all peer-checked:bg-primary peer-disabled:opacity-50" }
                                }
                            }

                            // Default Zap Visibility
                            div { class: "space-y-2 pt-3 border-t border-border/60",
                                span { class: "text-sm font-medium text-foreground block",
                                    "Default Zap Visibility"
                                }
                                div { class: "grid grid-cols-2 sm:grid-cols-4 gap-2",
                                    for (mode, label) in [
                                        (ZapVisibility::Public, "Public"),
                                        (ZapVisibility::Anonymous, "Anonymous"),
                                        (ZapVisibility::Private, "Private"),
                                        (ZapVisibility::NonZap, "Non-Zap"),
                                    ] {
                                        button {
                                            key: "default-vis-{label}",
                                            r#type: "button",
                                            disabled: !payments.enabled,
                                            class: if active_vis == mode {
                                                "px-3 py-1.5 rounded-lg bg-primary text-primary-foreground text-xs font-semibold transition cursor-pointer disabled:opacity-50"
                                            } else {
                                                "px-3 py-1.5 rounded-lg bg-secondary text-secondary-foreground hover:bg-secondary/80 text-xs font-medium transition cursor-pointer disabled:opacity-50"
                                            },
                                            onclick: move |_| {
                                                spawn(async move {
                                                    let mut prefs = settings_store::SETTINGS.peek().payments.clone();
                                                    prefs.default_zap_visibility = mode;
                                                    settings_store::update_payment_preferences(prefs).await;
                                                });
                                            },
                                            "{label}"
                                        }
                                    }
                                }
                                p { class: "text-xs text-muted-foreground", "{active_vis_desc}" }
                            }

                            // Custom Zap Preset Amounts
                            div { class: "space-y-2.5 pt-3 border-t border-border/60",
                                div { class: "space-y-0.5",
                                    span { class: "text-sm font-medium text-foreground block",
                                        "Zap Preset Amounts (sats)"
                                    }
                                    span { class: "text-xs text-muted-foreground block",
                                        "Sorted automatically (1–21,000,000 sats, up to {quick_zap::MAX_ZAP_PRESET_COUNT} chips). The first preset is used for 1-Tap Quick-Zap."
                                    }
                                }

                                div { class: "flex flex-wrap gap-1.5",
                                    for (idx, preset) in sanitized_presets.iter().copied().enumerate() {
                                        {
                                            let can_remove = sanitized_presets.len() > 1;
                                            let presets_for_remove = sanitized_presets.clone();
                                            rsx! {
                                                span {
                                                    key: "zap-preset-chip-{preset}",
                                                    class: if idx == 0 && payments.quick_zap_enabled {
                                                        "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-semibold bg-amber-500/15 border border-amber-500/30 text-amber-700 dark:text-amber-300 tabular-nums"
                                                    } else {
                                                        "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-muted border border-border text-foreground tabular-nums"
                                                    },
                                                    "{format_sats_exact(preset)}"
                                                    if idx == 0 && payments.quick_zap_enabled {
                                                        span { class: "text-[10px] font-semibold uppercase tracking-wide opacity-80",
                                                            "1-tap"
                                                        }
                                                    }
                                                    if can_remove {
                                                        button {
                                                            r#type: "button",
                                                            disabled: !payments.enabled,
                                                            aria_label: "Remove {preset} sats preset",
                                                            class: "ml-0.5 text-muted-foreground hover:text-destructive transition cursor-pointer disabled:opacity-40",
                                                            onclick: move |_| {
                                                                let next_list: Vec<u64> = presets_for_remove
                                                                    .iter()
                                                                    .copied()
                                                                    .filter(|&v| v != preset)
                                                                    .collect();
                                                                let sanitized = quick_zap::sanitize_zap_presets(&next_list);
                                                                zap_presets_dirty.set(false);
                                                                zap_presets_error.set(None);
                                                                zap_presets_saved.set(true);
                                                                zap_presets_input.set(quick_zap::format_presets_csv(&sanitized));
                                                                spawn(async move {
                                                                    let mut prefs = settings_store::SETTINGS.peek().payments.clone();
                                                                    prefs.zap_preset_amounts = sanitized;
                                                                    settings_store::update_payment_preferences(prefs).await;
                                                                });
                                                            },
                                                            "×"
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }

                                div { class: "flex flex-wrap sm:flex-nowrap gap-2",
                                    input {
                                        r#type: "text",
                                        disabled: !payments.enabled,
                                        class: "flex-1 min-w-0 px-3 py-2 rounded-xl border border-border bg-background text-sm font-mono text-foreground disabled:opacity-50",
                                        placeholder: "21, 100, 500, 1000, 5000",
                                        value: "{zap_presets_input}",
                                        oninput: move |evt| {
                                            zap_presets_input.set(evt.value());
                                            zap_presets_dirty.set(true);
                                            zap_presets_saved.set(false);
                                            zap_presets_error.set(None);
                                        },
                                    }
                                    button {
                                        r#type: "button",
                                        disabled: !payments.enabled,
                                        class: "px-4 py-2 rounded-xl text-xs font-semibold bg-secondary text-secondary-foreground hover:bg-secondary/80 transition cursor-pointer disabled:opacity-50 shrink-0",
                                        onclick: move |_| {
                                            let raw = zap_presets_input.peek().clone();
                                            match quick_zap::parse_preset_csv(&raw) {
                                                Ok(parsed) => {
                                                    zap_presets_error.set(None);
                                                    zap_presets_dirty.set(false);
                                                    zap_presets_saved.set(true);
                                                    zap_presets_input.set(quick_zap::format_presets_csv(&parsed));
                                                    spawn(async move {
                                                        let mut prefs = settings_store::SETTINGS.peek().payments.clone();
                                                        prefs.zap_preset_amounts = parsed;
                                                        settings_store::update_payment_preferences(prefs).await;
                                                    });
                                                }
                                                Err(err) => {
                                                    zap_presets_error.set(Some(err));
                                                    zap_presets_saved.set(false);
                                                }
                                            }
                                        },
                                        if *zap_presets_saved.read() { "Saved" } else { "Save" }
                                    }
                                    button {
                                        r#type: "button",
                                        disabled: !payments.enabled,
                                        class: "px-3 py-2 rounded-xl text-xs font-medium border border-border bg-background hover:bg-accent text-foreground transition cursor-pointer disabled:opacity-50 shrink-0",
                                        onclick: move |_| {
                                            let defaults = settings_store::default_zap_preset_amounts();
                                            zap_presets_error.set(None);
                                            zap_presets_dirty.set(false);
                                            zap_presets_saved.set(true);
                                            zap_presets_input.set(quick_zap::format_presets_csv(&defaults));
                                            spawn(async move {
                                                let mut prefs = settings_store::SETTINGS.peek().payments.clone();
                                                prefs.zap_preset_amounts = defaults;
                                                settings_store::update_payment_preferences(prefs).await;
                                            });
                                        },
                                        "Reset"
                                    }
                                }

                                if let Some(ref err) = *zap_presets_error.read() {
                                    p { class: "text-xs text-destructive", "{err}" }
                                }
                            }
                        }
                    }
                }

                // ── 4. Cross-Asset & Checkout Options ──
                section { class: "rounded-2xl border border-border bg-card p-5 space-y-4",
                    div { class: "space-y-1",
                        h2 { class: "text-base font-semibold text-foreground",
                            "Cross-Asset & Checkout Options"
                        }
                        p { class: "text-xs text-muted-foreground",
                            "Controls that apply across currencies during zaps and Marketplace checkout."
                        }
                    }

                    RailToggleTile {
                        title: "Multi-Asset Payment Targets (NIP-A3 PayTo)",
                        subtitle: if cfg!(all(feature = "bch", feature = "scruple")) {
                            "Display merchants' published Lightning, Bitcoin, Bitcoin Cash, Scruple, BIP-353 & multi-currency payto targets."
                        } else if cfg!(feature = "bch") {
                            "Display merchants' published Lightning, Bitcoin, Bitcoin Cash, BIP-353 & multi-currency payto targets."
                        } else if cfg!(feature = "scruple") {
                            "Display merchants' published Lightning, Bitcoin, Scruple, BIP-353 & multi-currency payto targets."
                        } else {
                            "Display merchants' published Lightning, BIP-353 & multi-currency payto targets."
                        },
                        enabled: is_effective_rail(rail_ids::NIP_A3_PAYTO),
                        disabled: !payments.enabled,
                        on_toggle: move |on| {
                            spawn(async move {
                                settings_store::toggle_payment_rail(rail_ids::NIP_A3_PAYTO, on).await;
                            });
                        },
                    }

                    div { class: "flex items-center justify-between gap-4 pt-1",
                        div {
                            span { class: "text-sm font-medium text-foreground block",
                                "Always show payment picker before paying"
                            }
                            span { class: "text-xs text-muted-foreground",
                                "Display all enabled providers for the transaction's currency instead of silently firing your top provider."
                            }
                        }
                        label { class: "relative inline-flex items-center cursor-pointer shrink-0",
                            input {
                                r#type: "checkbox",
                                class: "sr-only peer",
                                checked: payments.ask_before_paying,
                                disabled: !payments.enabled,
                                onchange: move |evt| {
                                    let ask = evt.checked();
                                    spawn(async move {
                                        settings_store::set_payments_ask_before_paying(ask).await;
                                    });
                                },
                            }
                            div { class: "w-10 h-5 bg-muted rounded-full peer peer-checked:after:translate-x-full after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-background after:border after:border-border after:rounded-full after:h-4 after:w-4 after:transition-all peer-checked:bg-primary peer-disabled:opacity-50" }
                        }
                    }
                }

                // ── 4. Unified 24-Word BIP-39 Funding Key (omitted on playstore) ──
                {
                    #[cfg(any(feature = "cashu", feature = "mostro", feature = "scruple", feature = "bch", feature = "btc", feature = "spark"))]
                    {
                        rsx! {
                            section { class: "rounded-2xl border border-border bg-card p-5 space-y-4",
                                div { class: "flex items-start justify-between gap-4",
                                    div { class: "flex items-start gap-3",
                                        div { class: "w-9 h-9 rounded-xl bg-primary/10 border border-primary/20 flex items-center justify-center shrink-0",
                                            KeyIcon { class: "w-4.5 h-4.5 text-primary" }
                                        }
                                        div { class: "space-y-1",
                                            div { class: "flex flex-wrap items-center gap-2",
                                                h2 { class: "text-base font-semibold text-foreground",
                                                    "Unified 24-Word BIP-39 Funding Key"
                                                }
                                                if is_pq_funds_key {
                                                    span { class: "inline-flex items-center gap-1 text-[11px] font-medium px-2 py-0.5 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300",
                                                        ShieldIcon { class: "w-3 h-3" }
                                                        "24 words · Post-Quantum Ready"
                                                    }
                                                } else if has_funds_key {
                                                    span { class: "inline-flex items-center gap-1 text-[11px] font-medium px-2 py-0.5 rounded-full bg-amber-500/12 text-amber-700 dark:text-amber-300",
                                                        ShieldIcon { class: "w-3 h-3" }
                                                        "12 words · Upgrade to 24 Words"
                                                    }
                                                } else {
                                                    span { class: "text-[11px] font-medium px-2 py-0.5 rounded-full bg-muted text-muted-foreground",
                                                        "Not set up yet"
                                                    }
                                                }
                                            }
                                            p { class: "text-xs text-muted-foreground leading-relaxed",
                                                "One standard 24-word post-quantum BIP-39 recovery phrase deterministically powers your built-in self-custodial wallets without key collisions. Imported legacy 12-word phrases remain supported."
                                            }
                                        }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "shrink-0 px-3.5 py-2 rounded-xl text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                                        onclick: move |_| {
                                            *onboarding::FUNDS_KEY_MODAL_OPEN.write() = true;
                                        },
                                        if is_pq_funds_key {
                                            "Manage Phrase"
                                        } else if has_funds_key {
                                            "Upgrade / Manage"
                                        } else {
                                            "Set Up Key"
                                        }
                                    }
                                }

                                // Active Derived Wallets
                                div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2 pt-1",
                                    {
                                        #[cfg(feature = "spark")]
                                        {
                                            rsx! {
                                                div { class: "p-3 rounded-xl border border-border/70 bg-muted/15 space-y-1 sm:col-span-2",
                                                    div { class: "flex items-center justify-between gap-2",
                                                        span { class: "text-xs font-semibold text-foreground", "Spark Bitcoin Lightning (L2 + LN)" }
                                                        span { class: "text-[10px] font-medium px-1.5 py-0.5 rounded bg-orange-500/12 text-orange-700 dark:text-orange-300", "12 / 24 Words" }
                                                    }
                                                    p { class: "text-[11px] font-mono text-muted-foreground",
                                                        "{derivation_paths::SPARK_BIP32_PATH}"
                                                    }
                                                }
                                            }
                                        }
                                        #[cfg(not(feature = "spark"))]
                                        {
                                            rsx! {}
                                        }
                                    }
                                    {
                                        #[cfg(feature = "cashu")]
                                        {
                                            rsx! {
                                                div { class: "p-3 rounded-xl border border-border/70 bg-muted/15 space-y-1",
                                                    div { class: "flex items-center justify-between gap-2",
                                                        span { class: "text-xs font-semibold text-foreground", "Cashu Ecash & Nutzaps" }
                                                        span { class: "text-[10px] font-medium px-1.5 py-0.5 rounded bg-emerald-500/12 text-emerald-700 dark:text-emerald-300", "Active" }
                                                    }
                                                    p { class: "text-[11px] font-mono text-muted-foreground",
                                                        "{derivation_paths::CASHU_P2PK_PATH}"
                                                    }
                                                }
                                            }
                                        }
                                        #[cfg(not(feature = "cashu"))]
                                        {
                                            rsx! {}
                                        }
                                    }
                                    {
                                        #[cfg(feature = "mostro")]
                                        {
                                            rsx! {
                                                div { class: "p-3 rounded-xl border border-border/70 bg-muted/15 space-y-1",
                                                    div { class: "flex items-center justify-between gap-2",
                                                        span { class: "text-xs font-semibold text-foreground", "Mostro P2P Trading" }
                                                        span { class: "text-[10px] font-medium px-1.5 py-0.5 rounded bg-emerald-500/12 text-emerald-700 dark:text-emerald-300", "Active" }
                                                    }
                                                    p { class: "text-[11px] font-mono text-muted-foreground",
                                                        "{derivation_paths::MOSTRO_ACCOUNT_PREFIX}"
                                                    }
                                                }
                                            }
                                        }
                                        #[cfg(not(feature = "mostro"))]
                                        {
                                            rsx! {}
                                        }
                                    }
                                    {
                                        #[cfg(feature = "scruple")]
                                        {
                                            rsx! {
                                                div { class: "p-3 rounded-xl border border-border/70 bg-muted/15 space-y-1 sm:col-span-2",
                                                    div { class: "flex items-center justify-between gap-2",
                                                        span { class: "text-xs font-semibold text-foreground", "Scruple L1 + SIP-0002 eCash (Post-Quantum)" }
                                                        span { class: "text-[10px] font-medium px-1.5 py-0.5 rounded bg-teal-500/12 text-teal-700 dark:text-teal-300", "24 Words" }
                                                    }
                                                    p { class: "text-[11px] font-mono text-muted-foreground",
                                                        "{derivation_paths::SCRUPLE_ONCHAIN_SPEC} · {derivation_paths::SCRUPLE_ECASH_SPEC}"
                                                    }
                                                }
                                            }
                                        }
                                        #[cfg(not(feature = "scruple"))]
                                        {
                                            rsx! {}
                                        }
                                    }
                                    {
                                        #[cfg(feature = "bch")]
                                        {
                                            rsx! {
                                                div { class: "p-3 rounded-xl border border-border/70 bg-muted/15 space-y-1 sm:col-span-2",
                                                    div { class: "flex items-center justify-between gap-2",
                                                        span { class: "text-xs font-semibold text-foreground", "Bitcoin Cash (BIP-44)" }
                                                        span { class: "text-[10px] font-medium px-1.5 py-0.5 rounded bg-emerald-500/12 text-emerald-700 dark:text-emerald-300", "12 / 24 Words" }
                                                    }
                                                    p { class: "text-[11px] font-mono text-muted-foreground",
                                                        "{derivation_paths::BCH_BIP44_PATH}"
                                                    }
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
                        }
                    }
                    #[cfg(not(any(feature = "cashu", feature = "mostro", feature = "scruple", feature = "bch", feature = "btc", feature = "spark")))]
                    {
                        rsx! {}
                    }
                }

                // ── 5. BOLT12 Offers (NIP-B1 kind:10058 — all builds incl. playstore) ──
                {
                    let current_offers = bolt12_offers.read().clone();
                    let saved_offers = bolt12_saved_offers.read().clone();
                    let offers_dirty = current_offers != saved_offers
                        || !bolt12_input.read().trim().is_empty();
                    let offer_count = current_offers.len();
                    let count_label = if offer_count == 1 {
                        "1 offer".to_string()
                    } else {
                        format!("{offer_count} offers")
                    };
                    let refresh_pubkey = auth_pubkey.clone();
                    rsx! {
                        section { class: "rounded-2xl border border-border bg-card p-5 space-y-4",
                            div { class: "flex flex-wrap items-start justify-between gap-3",
                                div { class: "space-y-1 min-w-0",
                                    div { class: "flex flex-wrap items-center gap-2",
                                        BoltIcon { class: "w-4.5 h-4.5 text-amber-500 shrink-0" }
                                        h2 { class: "text-sm font-semibold text-foreground",
                                            "BOLT12 Offers (kind:10058)"
                                        }
                                        SettingsStatusPill {
                                            label: count_label,
                                            tone: if offer_count > 0 {
                                                SettingsTone::Amber
                                            } else {
                                                SettingsTone::Neutral
                                            },
                                        }
                                        if nwc_bolt12_ready {
                                            SettingsStatusPill {
                                                label: "NWC BOLT12 Pay Ready".to_string(),
                                                tone: SettingsTone::Emerald,
                                            }
                                        }
                                    }
                                    p { class: "text-xs text-muted-foreground leading-relaxed",
                                        "Manage your published Bitcoin mainnet BOLT12 offer list (NIP-B1) so Nostr zappers and BOLT12-capable NWC wallets can pay you without static invoices."
                                    }
                                }
                                if let Some(pk_for_refresh) = refresh_pubkey {
                                    button {
                                        r#type: "button",
                                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl text-xs font-medium border border-border bg-background hover:bg-accent text-foreground disabled:opacity-50 transition cursor-pointer shrink-0",
                                        disabled: *bolt12_loading.read() || *bolt12_saving.read(),
                                        onclick: move |_| {
                                            let pk = pk_for_refresh.clone();
                                            let stamp = bolt12_stale.bump();
                                            bolt12_loading.set(true);
                                            bolt12_status.set(None);
                                            spawn(async move {
                                                let refreshed =
                                                    bolt12_store::refresh_recipient_bolt12_offers(&pk).await;
                                                if bolt12_stale.is_stale(stamp) {
                                                    return;
                                                }
                                                bolt12_offers.set(refreshed.clone());
                                                bolt12_saved_offers.set(refreshed);
                                                bolt12_loading.set(false);
                                            });
                                        },
                                        RefreshIcon { class: "w-3.5 h-3.5" }
                                        if *bolt12_loading.read() { "Refreshing…" } else { "Refresh" }
                                    }
                                }
                            }

                            if current_offers.is_empty() {
                                div { class: "rounded-xl border border-dashed border-border/80 bg-muted/15 px-3.5 py-3 text-xs text-muted-foreground",
                                    if *bolt12_loading.read() {
                                        "Loading your published kind:10058 BOLT12 offers…"
                                    } else {
                                        "No BOLT12 offers published yet. Add a Bitcoin mainnet lno1… offer below to receive NIP-B1 BOLT12 zaps."
                                    }
                                }
                            } else {
                                div { class: "space-y-2",
                                    for offer in current_offers.iter() {
                                        {
                                            let offer_str = offer.clone();
                                            let offer_remove = offer.clone();
                                            let short = shorten_bolt12_offer(&offer_str);
                                            let badge = format_bolt12_offer_badge(&offer_str);
                                            let desc = bolt12::decode_bolt12_offer(&offer_str)
                                                .ok()
                                                .and_then(|s| s.description);
                                            rsx! {
                                                div {
                                                    key: "{offer_str}",
                                                    class: "flex items-center justify-between gap-2.5 px-3 py-2.5 rounded-xl border border-border/80 bg-muted/15",
                                                    div { class: "min-w-0 flex-1 space-y-0.5",
                                                        div { class: "flex items-center gap-2 min-w-0",
                                                            span {
                                                                class: "font-mono text-xs text-foreground truncate",
                                                                title: "{offer_str}",
                                                                "{short}"
                                                            }
                                                            span { class: "text-[10px] font-medium px-1.5 py-0.5 rounded bg-muted text-muted-foreground shrink-0",
                                                                "{badge}"
                                                            }
                                                        }
                                                        if let Some(d) = desc {
                                                            p { class: "text-[11px] text-muted-foreground truncate",
                                                                "{d}"
                                                            }
                                                        }
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        class: "p-1.5 rounded-lg text-muted-foreground hover:text-destructive hover:bg-destructive/10 transition cursor-pointer shrink-0",
                                                        title: "Remove BOLT12 offer",
                                                        aria_label: "Remove BOLT12 offer",
                                                        onclick: move |_| {
                                                            let target = offer_remove.clone();
                                                            bolt12_offers.with_mut(|list| {
                                                                list.retain(|item| !item.eq_ignore_ascii_case(&target));
                                                            });
                                                            bolt12_status.set(None);
                                                        },
                                                        XIcon { class: "w-4 h-4" }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            div { class: "flex flex-wrap sm:flex-nowrap gap-2",
                                input {
                                    r#type: "text",
                                    class: "flex-1 min-w-0 px-3 py-2 rounded-xl border border-border bg-background text-xs font-mono text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                    placeholder: "lno1… (Bitcoin mainnet BOLT12 offer)",
                                    value: "{bolt12_input}",
                                    oninput: move |evt| {
                                        bolt12_input.set(evt.value());
                                        bolt12_input_error.set(None);
                                        bolt12_status.set(None);
                                    },
                                }
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl text-xs font-semibold bg-secondary text-secondary-foreground hover:bg-secondary/80 transition cursor-pointer shrink-0",
                                    onclick: move |_| {
                                        let raw = bolt12_input.peek().clone();
                                        let mut next = bolt12_offers.peek().clone();
                                        match add_validated_bolt12_offer(&mut next, &raw) {
                                            Ok(_) => {
                                                bolt12_offers.set(next);
                                                bolt12_input.set(String::new());
                                                bolt12_input_error.set(None);
                                                bolt12_status.set(None);
                                            }
                                            Err(msg) => {
                                                bolt12_input_error.set(Some(msg));
                                            }
                                        }
                                    },
                                    PlusIcon { class: "w-3.5 h-3.5" }
                                    "Add Offer"
                                }
                            }

                            if let Some(err_msg) = bolt12_input_error.read().as_ref() {
                                p { class: "text-xs text-destructive", "{err_msg}" }
                            }

                            if let Some(status) = bolt12_status.read().as_ref() {
                                match status {
                                    Ok(msg) => rsx! {
                                        p { class: "text-xs text-emerald-600 dark:text-emerald-400", "{msg}" }
                                    },
                                    Err(msg) => rsx! {
                                        p { class: "text-xs text-destructive", "{msg}" }
                                    },
                                }
                            }

                            div { class: "flex flex-wrap items-center justify-between gap-2 pt-1 border-t border-border/60",
                                span { class: "text-[11px] text-muted-foreground",
                                    if !has_signer_global {
                                        "Sign in with a Nostr signer to publish your kind:10058 offer list."
                                    } else if offers_dirty {
                                        "You have unpublished changes to your kind:10058 BOLT12 offer list."
                                    } else {
                                        "Synced with your Nostr profile (kind:10058)."
                                    }
                                }
                                button {
                                    r#type: "button",
                                    class: "px-4 py-2 rounded-xl text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 transition cursor-pointer shrink-0",
                                    disabled: !has_signer_global || *bolt12_saving.read() || !offers_dirty,
                                    onclick: move |_| {
                                        let pending = bolt12_input.peek().trim().to_string();
                                        let mut list = bolt12_offers.peek().clone();
                                        if !pending.is_empty() {
                                            match add_validated_bolt12_offer(&mut list, &pending) {
                                                Ok(_) => {
                                                    bolt12_offers.set(list.clone());
                                                    bolt12_input.set(String::new());
                                                    bolt12_input_error.set(None);
                                                }
                                                Err(msg) => {
                                                    bolt12_input_error.set(Some(msg));
                                                    return;
                                                }
                                            }
                                        }
                                        bolt12_saving.set(true);
                                        bolt12_status.set(None);
                                        spawn(async move {
                                            match bolt12_store::publish_bolt12_offer_list(list.clone()).await {
                                                Ok(_) => {
                                                    bolt12_saved_offers.set(list);
                                                    bolt12_status.set(Some(Ok(
                                                        "Published BOLT12 Offer List (kind:10058) to your relays."
                                                            .to_string(),
                                                    )));
                                                }
                                                Err(e) => {
                                                    bolt12_status.set(Some(Err(e)));
                                                }
                                            }
                                            bolt12_saving.set(false);
                                        });
                                    },
                                    if *bolt12_saving.read() {
                                        "Publishing…"
                                    } else {
                                        "Publish Offer List"
                                    }
                                }
                            }
                        }
                    }
                }

                // ── 6. Bitcoin L1 On-Chain & Verification (all builds incl. playstore) ──
                section { class: "rounded-2xl border border-border bg-card p-5 space-y-4",
                    div { class: "flex flex-wrap items-center justify-between gap-2",
                        div { class: "flex items-center gap-2",
                            ShieldIcon { class: "w-4.5 h-4.5 text-amber-500" }
                            h2 { class: "text-sm font-semibold text-foreground",
                                "Bitcoin L1 On-Chain & Verification"
                            }
                        }
                        SettingsStatusPill {
                            label: if payments.enable_onchain_zap_verification {
                                "Verification On".to_string()
                            } else {
                                "Opt-In Off".to_string()
                            },
                            tone: if payments.enable_onchain_zap_verification {
                                SettingsTone::Emerald
                            } else {
                                SettingsTone::Neutral
                            },
                        }
                    }

                    // Esplora HTTP API Endpoint
                    div { class: "space-y-2",
                        label { class: "block text-xs font-semibold text-foreground",
                            "Esplora API Endpoint (Optional)"
                        }
                        p { class: "text-xs text-muted-foreground leading-relaxed",
                            "Custom Esplora-compatible Bitcoin HTTP API for on-chain lookups and NIP-BC verification. Leave blank to fall back to your Mempool Explorer endpoint. Self-hosted LAN/localhost and http://*.onion endpoints are supported (configure Tor / SOCKS5h in Settings → Network for .onion routing)."
                        }
                        div { class: "flex flex-wrap sm:flex-nowrap gap-2",
                            input {
                                r#type: "url",
                                class: "flex-1 min-w-0 px-3 py-2 rounded-xl border border-border bg-background text-sm font-mono text-foreground placeholder:text-muted-foreground",
                                value: "{esplora_input}",
                                oninput: move |evt| {
                                    esplora_input.set(evt.value());
                                    esplora_dirty.set(true);
                                    esplora_error.set(None);
                                    esplora_saved.set(false);
                                },
                                placeholder: "https://blockstream.info/api or http://<host>.onion/api",
                            }
                            button {
                                r#type: "button",
                                class: "px-4 py-2 rounded-xl text-xs font-semibold bg-secondary text-secondary-foreground hover:bg-secondary/80 transition cursor-pointer shrink-0",
                                onclick: move |_| {
                                    let raw = esplora_input.peek().clone();
                                    match validate_esplora_endpoint_input(&raw) {
                                        Ok(validated) => {
                                            esplora_error.set(None);
                                            esplora_input.set(validated.clone().unwrap_or_default());
                                            esplora_dirty.set(false);
                                            spawn(async move {
                                                let mut prefs =
                                                    settings_store::SETTINGS.peek().payments.clone();
                                                prefs.esplora_endpoint = validated;
                                                settings_store::update_payment_preferences(prefs).await;
                                                esplora_saved.set(true);
                                            });
                                        }
                                        Err(msg) => {
                                            esplora_error.set(Some(msg));
                                            esplora_saved.set(false);
                                        }
                                    }
                                },
                                if *esplora_saved.read() { "Saved" } else { "Save" }
                            }
                            button {
                                r#type: "button",
                                class: "px-3 py-2 rounded-xl text-xs font-medium border border-border bg-background hover:bg-accent text-foreground transition cursor-pointer shrink-0",
                                onclick: move |_| {
                                    esplora_input.set(String::new());
                                    esplora_dirty.set(false);
                                    esplora_error.set(None);
                                    spawn(async move {
                                        let mut prefs =
                                            settings_store::SETTINGS.peek().payments.clone();
                                        prefs.esplora_endpoint = None;
                                        settings_store::update_payment_preferences(prefs).await;
                                        esplora_saved.set(true);
                                    });
                                },
                                "Reset"
                            }
                        }
                        if let Some(err_msg) = esplora_error.read().as_ref() {
                            p { class: "text-xs text-destructive", "{err_msg}" }
                        }
                    }

                    // Opt-in kind:8333 On-Chain Zap Verification Toggle
                    div { class: "pt-3 border-t border-border/60 flex items-start justify-between gap-4",
                        div { class: "space-y-1",
                            span { class: "text-xs font-semibold text-foreground block",
                                "Verify On-Chain Bitcoin Zaps (kind:8333)"
                            }
                            p { class: "text-xs text-muted-foreground leading-relaxed",
                                "Opt in to verify NIP-BC on-chain Bitcoin zap receipts against your Esplora endpoint (confirmations and recipient output amounts). Off by default so third-party explorers are never queried without consent."
                            }
                        }
                        label { class: "relative inline-flex items-center cursor-pointer shrink-0 mt-0.5",
                            input {
                                r#type: "checkbox",
                                class: "sr-only peer",
                                checked: payments.enable_onchain_zap_verification,
                                onchange: move |evt| {
                                    let enabled = evt.checked();
                                    spawn(async move {
                                        let mut prefs =
                                            settings_store::SETTINGS.peek().payments.clone();
                                        prefs.enable_onchain_zap_verification = enabled;
                                        settings_store::update_payment_preferences(prefs).await;
                                    });
                                },
                            }
                            div { class: "w-11 h-6 bg-muted peer-focus:outline-hidden rounded-full peer peer-checked:after:translate-x-full after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-background after:border after:border-border after:rounded-full after:h-5 after:w-5 after:transition-all peer-checked:bg-primary" }
                        }
                    }
                }

                // ── 7. Bitcoin Explorer / Mempool Endpoint ──
                section { class: "rounded-2xl border border-border bg-card p-5 space-y-3",
                    div { class: "flex items-center gap-2",
                        BitcoinIcon { class: "w-4.5 h-4.5 text-orange-500" }
                        h2 { class: "text-sm font-semibold text-foreground",
                            "Mempool Explorer Endpoint"
                        }
                    }
                    p { class: "text-xs text-muted-foreground",
                        "Used for Bitcoin transaction lookups and fee estimates."
                    }
                    div { class: "flex gap-2",
                        input {
                            r#type: "url",
                            class: "flex-1 px-3 py-2 rounded-xl border border-border bg-background text-sm font-mono",
                            value: "{mempool_input}",
                            oninput: move |evt| {
                                mempool_input.set(evt.value());
                                mempool_saved.set(false);
                            },
                            placeholder: "https://mempool.space/api",
                        }
                        button {
                            r#type: "button",
                            class: "px-4 py-2 rounded-xl text-xs font-semibold bg-secondary text-secondary-foreground hover:bg-secondary/80 transition cursor-pointer",
                            onclick: move |_| {
                                let url = mempool_input.read().trim().to_string();
                                if !url.is_empty() {
                                    spawn(async move {
                                        settings_store::update_mempool_endpoint(url).await;
                                        mempool_saved.set(true);
                                    });
                                }
                            },
                            if *mempool_saved.read() { "Saved" } else { "Save" }
                        }
                        button {
                            r#type: "button",
                            class: "px-3 py-2 rounded-xl text-xs font-medium border border-border bg-background hover:bg-accent text-foreground transition cursor-pointer",
                            onclick: move |_| {
                                mempool_input.set(settings_store::default_mempool_endpoint());
                                spawn(async move {
                                    settings_store::reset_mempool_endpoint().await;
                                    mempool_saved.set(true);
                                });
                            },
                            "Reset"
                        }
                    }
                }

                // ── 6. Mostro P2P Exchange portal (feature-gated) ──
                {
                    #[cfg(feature = "mostro")]
                    {
                        rsx! {
                            SettingsNavRow {
                                to: Route::SettingsMostro {},
                                title: "Mostro P2P Exchange Settings".to_string(),
                                subtitle: Some("Manage P2P trade keys, privacy mode, daemon selection, and mnemonic backup".to_string()),
                                icon: Some(rsx! { KeyIcon { class: "w-4 h-4".to_string() } }),
                                tone: SettingsTone::Amber,
                            }
                        }
                    }
                    #[cfg(not(feature = "mostro"))]
                    {
                        rsx! {}
                    }
                }

                // ── 7. Receiving Targets Tip ──
                div { class: "rounded-2xl border border-border/70 bg-muted/20 p-4 flex items-center justify-between gap-3",
                    div { class: "flex items-center gap-2.5",
                        GlobeIcon { class: "w-4.5 h-4.5 text-sky-500 shrink-0" }
                        div {
                            span { class: "text-xs font-semibold text-foreground block",
                                "Receiving Payments & Seller Payouts"
                            }
                            span { class: "text-xs text-muted-foreground",
                                if cfg!(feature = "spark") {
                                    "Claim and publish a hosted Spark Lightning Address in /wallet, set a custom `lud16` in Profile Edit, or publish multi-currency NIP-A3 `payto` targets on your profile."
                                } else {
                                    "Configure your Lightning address (`lud16`) in Profile Edit, or publish multi-currency NIP-A3 `payto` targets on your profile."
                                }
                            }
                        }
                    }
                }
            }

            if *show_nwc_modal.read() {
                NwcSetupModal { on_close: move |_| show_nwc_modal.set(false) }
            }
        }
    }
}

#[component]
fn RailPriorityList(
    #[props(into)] title: String,
    #[props(into)] subtitle: String,
    rails: Vec<String>,
) -> Element {
    let total = rails.len();
    rsx! {
        div { class: "pt-3 border-t border-border/60 space-y-2",
            div {
                span { class: "text-xs font-semibold text-foreground block", "{title}" }
                span { class: "text-[11px] text-muted-foreground", "{subtitle}" }
            }
            div { class: "space-y-1.5",
                for (idx, rail_id) in rails.iter().enumerate() {
                    {
                        let label = find_rail_spec(rail_id)
                            .map(|s| s.label)
                            .unwrap_or(rail_id.as_str());
                        let id_up = rail_id.clone();
                        let id_down = rail_id.clone();
                        rsx! {
                            div {
                                key: "{rail_id}",
                                class: "flex items-center justify-between gap-3 px-3 py-2 rounded-lg border border-border/70 bg-card/85",
                                div { class: "flex items-center gap-2.5 min-w-0",
                                    span { class: "w-5 h-5 rounded-full bg-primary/10 text-primary text-[11px] font-bold flex items-center justify-center shrink-0 tabular-nums",
                                        "{idx + 1}"
                                    }
                                    span { class: "text-xs font-medium text-foreground truncate",
                                        "{label}"
                                    }
                                }
                                div { class: "flex items-center gap-1 shrink-0",
                                    button {
                                        r#type: "button",
                                        class: "p-1 rounded-md hover:bg-accent disabled:opacity-30 transition cursor-pointer",
                                        disabled: idx == 0,
                                        aria_label: "Move up",
                                        onclick: move |_| {
                                            let id = id_up.clone();
                                            spawn(async move {
                                                settings_store::move_payment_rail_priority(&id, true).await;
                                            });
                                        },
                                        ChevronUpIcon { class: "w-4 h-4" }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "p-1 rounded-md hover:bg-accent disabled:opacity-30 transition cursor-pointer",
                                        disabled: idx + 1 >= total,
                                        aria_label: "Move down",
                                        onclick: move |_| {
                                            let id = id_down.clone();
                                            spawn(async move {
                                                settings_store::move_payment_rail_priority(&id, false).await;
                                            });
                                        },
                                        ChevronDownIcon { class: "w-4 h-4" }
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

#[component]
fn RailToggleTile(
    #[props(into)] title: String,
    #[props(into)] subtitle: String,
    enabled: bool,
    disabled: bool,
    on_toggle: EventHandler<bool>,
) -> Element {
    let cls = if enabled && !disabled {
        "rounded-xl border border-primary/45 bg-primary/5 p-3 space-y-1.5 transition"
    } else {
        "rounded-xl border border-border/80 bg-background/70 p-3 space-y-1.5 transition"
    };
    rsx! {
        div { class: "{cls}",
            div { class: "flex items-center justify-between gap-2",
                span { class: "text-xs font-semibold text-foreground", "{title}" }
                label { class: "relative inline-flex items-center cursor-pointer shrink-0",
                    input {
                        r#type: "checkbox",
                        class: "sr-only peer",
                        checked: enabled,
                        disabled: disabled,
                        onchange: move |evt| on_toggle.call(evt.checked()),
                    }
                    div { class: "w-9 h-5 bg-muted rounded-full peer peer-checked:after:translate-x-full after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-background after:border after:border-border after:rounded-full after:h-4 after:w-4 after:transition-all peer-checked:bg-primary peer-disabled:opacity-50" }
                }
            }
            p { class: "text-[11px] text-muted-foreground leading-snug", "{subtitle}" }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nwc_balance_and_history_formatters_respect_privacy_eye() {
        assert_eq!(format_nwc_badge(Some(21_000_000), true), "••••");
        assert_eq!(
            format_nwc_badge(Some(21_000_000), false),
            format_sats_exact(21_000)
        );
        assert_eq!(format_nwc_badge(None, true), "Connected");
        assert_eq!(format_nwc_badge(None, false), "Connected");

        assert_eq!(format_nwc_tx_amount(true, 1_500, true), "••••");
        assert_eq!(format_nwc_tx_amount(false, 1_500, true), "••••");
        assert_eq!(
            format_nwc_tx_amount(true, 1_500, false),
            format!("+{}", format_sats_exact(1_500))
        );
        assert_eq!(
            format_nwc_tx_amount(false, 1_500, false),
            format!("-{}", format_sats_exact(1_500))
        );
    }

    #[cfg(feature = "spark")]
    #[test]
    fn spark_badge_formatter_respects_privacy_eye() {
        assert_eq!(format_spark_ready_badge(10_000, Some("$9.00"), true), "••••");
        assert_eq!(format_spark_ready_badge(10_000, None, true), "••••");
        assert_eq!(
            format_spark_ready_badge(10_000, Some("$9.00"), false),
            format!("{} · ≈ $9.00", format_sats_exact(10_000))
        );
        assert_eq!(
            format_spark_ready_badge(10_000, None, false),
            format_sats_exact(10_000)
        );
    }

    #[cfg(feature = "cashu")]
    #[test]
    fn cashu_badge_formatter_respects_privacy_eye() {
        assert_eq!(format_cashu_badge(5_000, 2, true), "•••• · 2 mints");
        assert_eq!(
            format_cashu_badge(5_000, 2, false),
            format!("{} · 2 mints", format_sats_exact(5_000))
        );
    }

    #[cfg(feature = "scruple")]
    #[test]
    fn scruple_badge_formatter_respects_privacy_eye() {
        assert_eq!(format_scruple_badge(100_000, 1, true), "•••• · 1 fed(s)");
        assert_eq!(
            format_scruple_badge(100_000, 1, false),
            format!("{} · 1 fed(s)", format_scruple_auto(100_000))
        );
    }

    #[cfg(feature = "bch")]
    #[test]
    fn bch_badge_formatter_respects_privacy_eye() {
        assert_eq!(
            format_bch_badge(250_000, Some("$1.25"), 3, true),
            "•••• · 3 UTXO(s)"
        );
        assert_eq!(
            format_bch_badge(250_000, Some("$1.25"), 3, false),
            format!("{} ($1.25) · 3 UTXO(s)", format_bch_auto(250_000))
        );
        assert_eq!(
            format_bch_badge(250_000, None, 3, false),
            format!("{} · 3 UTXO(s)", format_bch_auto(250_000))
        );
    }

    #[test]
    fn esplora_endpoint_validation_allows_https_onion_lan_and_rejects_unsafe() {
        assert_eq!(validate_esplora_endpoint_input("   ").unwrap(), None);
        assert_eq!(
            validate_esplora_endpoint_input("https://blockstream.info/api/").unwrap(),
            Some("https://blockstream.info/api".to_string())
        );
        assert_eq!(
            validate_esplora_endpoint_input(
                "http://explorerzydxu5ecjrkwceayqybizmpjjznk5izmitf2modhcusuqlid.onion/api/"
            )
            .unwrap(),
            Some(
                "http://explorerzydxu5ecjrkwceayqybizmpjjznk5izmitf2modhcusuqlid.onion/api"
                    .to_string()
            )
        );
        assert_eq!(
            validate_esplora_endpoint_input("http://127.0.0.1:3000/api").unwrap(),
            Some("http://127.0.0.1:3000/api".to_string())
        );

        // Plain HTTP on clearnet public host is rejected.
        assert!(validate_esplora_endpoint_input("http://blockstream.info/api").is_err());
        // Embedded credentials are rejected.
        assert!(
            validate_esplora_endpoint_input("https://user:pass@blockstream.info/api").is_err()
        );
        // Link-local metadata IPs are rejected.
        assert!(validate_esplora_endpoint_input("http://169.254.169.254/latest").is_err());
        // Non-HTTP schemes are rejected.
        assert!(validate_esplora_endpoint_input("javascript:alert(1)").is_err());
    }

    #[test]
    fn settings_bolt12_offer_list_validates_and_deduplicates() {
        const AMOUNTLESS_OFFER: &str =
            "lno1pgx9getnwss8vetrw3hhyuckyypwa3eyt44h6txtxquqh7lz5djge4afgfjn7k4rgrkuag0jsd5xvxg";
        let mut offers = Vec::new();
        assert!(add_validated_bolt12_offer(&mut offers, "").is_err());
        assert!(add_validated_bolt12_offer(&mut offers, "noffer1invalid").is_err());

        let canon = add_validated_bolt12_offer(&mut offers, &AMOUNTLESS_OFFER.to_uppercase())
            .expect("valid mainnet offer");
        assert_eq!(canon, AMOUNTLESS_OFFER);
        assert_eq!(format_bolt12_offer_badge(&canon), "Amountless");
        assert!(shorten_bolt12_offer(&canon).contains('…'));
        assert!(add_validated_bolt12_offer(&mut offers, AMOUNTLESS_OFFER).is_err());
    }

    #[test]
    fn settings_nwc_bolt11_validator_supports_fixed_and_explicit_amountless() {
        use bitcoin::hashes::{sha256, Hash as _};
        use bitcoin::secp256k1::{Secp256k1, SecretKey};
        use lightning_invoice::{Currency, InvoiceBuilder, PaymentSecret};

        let build_inv = |msats: Option<u64>| {
            let secp = Secp256k1::new();
            let sk = SecretKey::from_slice(&[0x42; 32]).unwrap();
            let hash = sha256::Hash::hash(b"settings-nwc-test");
            let now = crate::platform::timestamp::now_secs();
            let mut b = InvoiceBuilder::new(Currency::Bitcoin)
                .description("Settings NWC".to_string())
                .payment_hash(hash)
                .payment_secret(PaymentSecret([0x55; 32]))
                .duration_since_epoch(std::time::Duration::from_secs(now))
                .expiry_time(std::time::Duration::from_secs(3600));
            if let Some(m) = msats {
                b = b.amount_milli_satoshis(m);
            }
            b.min_final_cltv_expiry_delta(40)
                .build_signed(|h| secp.sign_ecdsa_recoverable(h, &sk))
                .unwrap()
                .to_string()
        };

        let fixed = build_inv(Some(50_000));
        let ok_fixed = validate_settings_nwc_bolt11(&fixed, "").expect("fixed valid");
        assert_eq!(ok_fixed.sats, 50);
        assert_eq!(ok_fixed.amount_msats_override, None);

        let amountless = build_inv(None);
        assert!(settings_nwc_invoice_is_amountless(&amountless));
        assert!(validate_settings_nwc_bolt11(&amountless, "").is_err());
        assert!(validate_settings_nwc_bolt11(&amountless, "0").is_err());
        let ok_amt = validate_settings_nwc_bolt11(&amountless, "123").expect("explicit amount");
        assert_eq!(ok_amt.sats, 123);
        assert_eq!(ok_amt.amount_msats_override, Some(123_000));
    }
}
