use crate::components::ppq_import_form::PpqImportForm;
#[cfg(feature = "direct_digital_payments")]
use crate::components::LightningInvoicePanel;
use crate::hooks::use_provider_state_sync::ProviderStateSync;
use crate::hooks::use_stale_guard::{use_stale_guard, StaleGuard};
#[cfg(feature = "direct_digital_payments")]
use crate::platform;
use crate::services::ppq::{self, PpqApiKey, PpqApiKeyInput, PpqBalance};
#[cfg(feature = "direct_digital_payments")]
use crate::services::ppq::{PpqNwcAutoTopup, PpqTopupInvoice, PPQ_TOPUP_METHODS};
use crate::stores::ai_provider_store::PpqAccountState;
#[cfg(feature = "direct_digital_payments")]
use crate::stores::nwc_store;
use dioxus::prelude::*;
#[cfg(feature = "direct_digital_payments")]
use nostrblue_protocol::zeroize_string::ZeroizeString;
#[cfg(feature = "direct_digital_payments")]
use serde::{Deserialize, Serialize};

/// Format an NWC connection URI for safe UI display by stripping the `secret=`
/// parameter (and all other sensitive query values) and showing only a short
/// pubkey prefix plus relay host(s).
#[cfg(any(feature = "direct_digital_payments", test))]
fn redact_nwc_uri_for_display(raw: &str) -> String {
    let trimmed = raw.trim();
    let Ok(parsed) = url::Url::parse(trimmed) else {
        return "NWC wallet configured (secret redacted)".to_string();
    };
    if !parsed.scheme().eq_ignore_ascii_case("nostr+walletconnect") {
        return "NWC wallet configured (secret redacted)".to_string();
    }
    let pk_raw = parsed
        .host_str()
        .filter(|h| !h.is_empty())
        .or_else(|| {
            parsed
                .path_segments()
                .and_then(|mut s| s.next())
                .filter(|s| !s.is_empty())
        });
    let pk_summary = pk_raw.map(|pk| {
        let chars: Vec<char> = pk.chars().collect();
        if chars.len() > 16 {
            let head: String = chars[..8].iter().collect();
            let tail: String = chars[chars.len() - 6..].iter().collect();
            format!("{head}…{tail}")
        } else {
            pk.to_string()
        }
    });
    let mut relays: Vec<String> = Vec::new();
    for (k, v) in parsed.query_pairs() {
        if k.eq_ignore_ascii_case("relay") {
            let relay_display = url::Url::parse(v.trim())
                .ok()
                .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
                .filter(|h| !h.is_empty());
            if let Some(host) = relay_display
                && !relays.contains(&host)
            {
                relays.push(host);
                if relays.len() >= 2 {
                    break;
                }
            }
        }
    }
    match (pk_summary, relays.is_empty()) {
        (Some(pk), false) => format!("Wallet {pk} via {} (secret hidden)", relays.join(", ")),
        (Some(pk), true) => format!("Wallet {pk} (secret hidden)"),
        (None, false) => format!("NWC wallet via {} (secret hidden)", relays.join(", ")),
        (None, true) => "NWC wallet configured (secret hidden)".to_string(),
    }
}

#[cfg(feature = "direct_digital_payments")]
const PPQ_PENDING_INVOICE_PREFIX: &str = "nostr_blue_ppq_pending_invoice_";
#[cfg(feature = "direct_digital_payments")]
const PPQ_INVOICE_MAX_AGE_MS: u64 = 2 * 60 * 60 * 1000;

#[cfg(feature = "direct_digital_payments")]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct PersistedPpqInvoice {
    invoice: PpqTopupInvoice,
    saved_at_ms: u64,
}

#[cfg(feature = "direct_digital_payments")]
fn ppq_pending_invoice_key(account_key: &str) -> String {
    format!("{PPQ_PENDING_INVOICE_PREFIX}{account_key}")
}

#[cfg(feature = "direct_digital_payments")]
fn load_pending_ppq_invoice(account_key: &str) -> Option<PpqTopupInvoice> {
    let raw = platform::storage::get::<PersistedPpqInvoice>(&ppq_pending_invoice_key(account_key))
        .ok()?;
    let now_ms = platform::timestamp::now_millis();
    if now_ms.saturating_sub(raw.saved_at_ms) > PPQ_INVOICE_MAX_AGE_MS
        || raw.invoice.is_settled()
        || raw.invoice.is_expired_or_failed()
    {
        return None;
    }
    Some(raw.invoice)
}

#[cfg(feature = "direct_digital_payments")]
fn save_pending_ppq_invoice(account_key: &str, invoice: &PpqTopupInvoice) {
    let record = PersistedPpqInvoice {
        invoice: invoice.clone(),
        saved_at_ms: platform::timestamp::now_millis(),
    };
    let _ = platform::storage::set(&ppq_pending_invoice_key(account_key), &record);
}

#[cfg(feature = "direct_digital_payments")]
pub(crate) fn clear_pending_ppq_invoice(account_key: &str) {
    let _ = platform::storage::delete(&ppq_pending_invoice_key(account_key));
}

#[component]
pub fn PpqSettingsPanel(sync: ProviderStateSync, provider_state_ready: bool) -> Element {
    let ProviderStateSync {
        state,
        is_saving,
        save_error,
        save,
    } = sync;
    let mut is_saving = is_saving;
    #[cfg(feature = "direct_digital_payments")]
    let mut save_error = save_error;
    #[cfg(feature = "direct_digital_payments")]
    let mut account_action_loading = use_signal(|| false);
    #[cfg(not(feature = "direct_digital_payments"))]
    let account_action_loading = use_signal(|| false);
    let mut balance = use_signal(|| None::<PpqBalance>);
    let balance_loading = use_signal(|| false);
    let balance_error = use_signal(|| None::<String>);
    #[cfg(feature = "direct_digital_payments")]
    let mut topup_method = use_signal(|| "btc-lightning".to_string());
    #[cfg(feature = "direct_digital_payments")]
    let mut topup_amount = use_signal(|| "10".to_string());
    #[cfg(feature = "direct_digital_payments")]
    let mut topup_currency = use_signal(|| "USD".to_string());
    #[cfg(feature = "direct_digital_payments")]
    let mut topup_invoice = use_signal(|| {
        let account_key = crate::stores::ai_chat_store::current_account_key();
        load_pending_ppq_invoice(&account_key)
    });
    #[cfg(feature = "direct_digital_payments")]
    let mut topup_poll_paused = use_signal(|| false);
    #[cfg(feature = "direct_digital_payments")]
    let mut topup_settled_notice = use_signal(|| None::<String>);
    #[cfg(feature = "direct_digital_payments")]
    let mut topup_loading = use_signal(|| false);
    #[cfg(feature = "direct_digital_payments")]
    let mut topup_error = use_signal(|| None::<String>);
    #[cfg(feature = "direct_digital_payments")]
    let mut nwc = use_signal(|| None::<PpqNwcAutoTopup>);
    #[cfg(feature = "direct_digital_payments")]
    let mut nwc_loading = use_signal(|| false);
    #[cfg(feature = "direct_digital_payments")]
    let mut nwc_error = use_signal(|| None::<String>);
    #[cfg(feature = "direct_digital_payments")]
    let mut nwc_url = use_signal(ZeroizeString::default);
    #[cfg(feature = "direct_digital_payments")]
    let mut use_site_wallet = use_signal(|| false);
    #[cfg(feature = "direct_digital_payments")]
    let mut nwc_threshold = use_signal(|| "10".to_string());
    #[cfg(feature = "direct_digital_payments")]
    let mut nwc_topup_amount = use_signal(|| "10".to_string());
    let mut api_keys = use_signal(Vec::<PpqApiKey>::new);
    let keys_loading = use_signal(|| false);
    let mut keys_error = use_signal(|| None::<String>);
    let mut editing_key_id = use_signal(|| None::<String>);
    let mut key_name = use_signal(String::new);
    let mut key_usage_limit = use_signal(String::new);
    let mut key_reset_period = use_signal(String::new);
    let mut key_expire_at = use_signal(String::new);
    let mut key_form_loading = use_signal(|| false);
    let mut key_form_error = use_signal(|| None::<String>);
    let mut last_loaded_credit_id = use_signal(|| None::<String>);
    let request_generation = use_stale_guard();
    let mut show_import_form = use_signal(|| false);

    use_effect(move || {
        if !provider_state_ready {
            return;
        }

        let current_credit_id = state
            .read()
            .ppq_account
            .as_ref()
            .map(|account| account.credit_id.clone());
        if last_loaded_credit_id.read().as_ref() == current_credit_id.as_ref() {
            return;
        }

        last_loaded_credit_id.set(current_credit_id.clone());
        balance.set(None);
        api_keys.set(Vec::new());
        #[cfg(feature = "direct_digital_payments")]
        {
            nwc.set(None);
            nwc_url.set(ZeroizeString::default());
            use_site_wallet.set(false);
            topup_invoice.set(None);
            topup_error.set(None);
        }
        let generation = request_generation.bump();

        let Some(credit_id) = current_credit_id else {
            return;
        };

        let fallback_api_key = state
            .read()
            .ppq_account
            .as_ref()
            .map(|acct| {
                acct.managed_api_key
                    .as_deref()
                    .filter(|k| !k.trim().is_empty())
                    .unwrap_or(acct.api_key.as_str())
                    .trim()
                    .to_string()
            })
            .filter(|k| !k.is_empty());

        load_balance(
            balance,
            balance_loading,
            balance_error,
            credit_id.clone(),
            fallback_api_key,
            Some((request_generation, generation)),
        );
        load_api_keys(
            api_keys,
            keys_loading,
            keys_error,
            credit_id.clone(),
            Some((request_generation, generation)),
        );
        #[cfg(feature = "direct_digital_payments")]
        load_nwc(
            nwc,
            nwc_loading,
            nwc_error,
            credit_id,
            Some((request_generation, generation)),
        );
    });

    // Auto-poll pending PPQ top-up invoice every 3s until settled/expired
    #[cfg(feature = "direct_digital_payments")]
    {
        use_future(move || async move {
            let mut attempts = 0u32;
            let mut last_id: Option<String> = None;
            loop {
                let current_inv = topup_invoice.read().clone();
                let paused = *topup_poll_paused.read();
                let Some(inv) = current_inv else {
                    attempts = 0;
                    last_id = None;
                    platform::timer::sleep_ms(3000).await;
                    continue;
                };
                if paused || inv.is_settled() || inv.is_expired_or_failed() {
                    platform::timer::sleep_ms(3000).await;
                    continue;
                }
                let is_fresh = last_id.as_deref() != Some(inv.invoice_id.as_str());
                if is_fresh {
                    last_id = Some(inv.invoice_id.clone());
                    attempts = 0;
                } else {
                    platform::timer::sleep_ms(3000).await;
                }
                if topup_invoice
                    .peek()
                    .as_ref()
                    .map(|cur| cur.invoice_id.as_str())
                    != Some(inv.invoice_id.as_str())
                    || *topup_poll_paused.peek()
                {
                    continue;
                }
                attempts += 1;
                if attempts > 100 {
                    topup_poll_paused.set(true);
                    topup_error.set(Some(
                        "Automatic polling paused. Click \"Refresh Invoice Status\" to check manually."
                            .to_string(),
                    ));
                    continue;
                }
                let acct_opt = state.peek().ppq_account.clone();
                let Some(acct) = acct_opt else {
                    continue;
                };
                let api_key = acct
                    .managed_api_key
                    .as_deref()
                    .filter(|k| !k.trim().is_empty())
                    .unwrap_or(acct.api_key.as_str())
                    .trim()
                    .to_string();
                if api_key.is_empty() {
                    continue;
                }
                let session_gen = nostrblue_core::stores::auth_store::session_generation();
                let account_key = crate::stores::ai_chat_store::current_account_key();
                if let Ok(updated) = ppq::get_topup_status(&api_key, &inv.invoice_id).await {
                    if !nostrblue_core::stores::auth_store::session_current(session_gen) {
                        continue;
                    }
                    if updated.is_settled() {
                        clear_pending_ppq_invoice(&account_key);
                        topup_invoice.set(None);
                        topup_poll_paused.set(false);
                        topup_error.set(None);
                        topup_settled_notice.set(Some(
                            "Payment settled! Your PPQ credit balance has been updated."
                                .to_string(),
                        ));
                        load_balance(
                            balance,
                            balance_loading,
                            balance_error,
                            acct.credit_id.clone(),
                            Some(api_key),
                            None,
                        );
                    } else if updated.is_expired_or_failed() {
                        clear_pending_ppq_invoice(&account_key);
                        topup_invoice.set(None);
                        topup_poll_paused.set(false);
                        topup_error.set(Some(
                            "PPQ invoice expired or failed. Create a new invoice to try again."
                                .to_string(),
                        ));
                    } else {
                        save_pending_ppq_invoice(&account_key, &updated);
                        topup_invoice.set(Some(updated));
                    }
                }
            }
        });
    }

    let ppq_account = state.read().ppq_account.clone();
    let active_key_id = ppq_account
        .as_ref()
        .and_then(|account| account.active_api_key_id.clone());
    let api_keys_list = api_keys.read().clone();
    let account_credit_id = ppq_account
        .as_ref()
        .map(|account| account.credit_id.clone())
        .unwrap_or_default();
    // Effective key mirrors ppq_provider(): prefer the active managed chat key,
    // falling back to the account default key. Imported accounts have no
    // account-default key, so topup requests must use the managed key.
    #[cfg(feature = "direct_digital_payments")]
    let account_api_key = ppq_account
        .as_ref()
        .map(|account| {
            account
                .managed_api_key
                .as_deref()
                .filter(|key| !key.trim().is_empty())
                .unwrap_or(account.api_key.as_str())
                .trim()
                .to_string()
        })
        .unwrap_or_default();
    #[cfg(feature = "direct_digital_payments")]
    let main_nwc_status = nwc_store::NWC_STATUS.read().clone();
    #[cfg(feature = "direct_digital_payments")]
    let main_nwc_uri = nwc_store::current_nwc_uri();
    let refresh_balance_credit_id = account_credit_id.clone();
    let refresh_keys_credit_id = account_credit_id.clone();
    #[cfg(feature = "direct_digital_payments")]
    let refresh_nwc_credit_id = account_credit_id.clone();
    #[cfg(feature = "direct_digital_payments")]
    let create_topup_api_key = account_api_key.clone();
    #[cfg(feature = "direct_digital_payments")]
    let create_topup_credit_id = account_credit_id.clone();
    #[cfg(feature = "direct_digital_payments")]
    let refresh_topup_api_key = account_api_key.clone();
    #[cfg(feature = "direct_digital_payments")]
    let refresh_topup_credit_id = account_credit_id.clone();
    #[cfg(feature = "direct_digital_payments")]
    let connect_nwc_credit_id = account_credit_id.clone();
    #[cfg(feature = "direct_digital_payments")]
    let disconnect_nwc_credit_id = account_credit_id.clone();
    let key_form_credit_id = account_credit_id.clone();

    rsx! {
        div { class: "rounded-xl border border-border bg-card p-6 space-y-6",
            div {
                h3 { class: "text-base font-semibold text-foreground", "Built-In PPQ Account" }
                {
                    #[cfg(feature = "direct_digital_payments")]
                    const PPQ_HEADER_COPY: &str = "PPQ is the default built-in AI provider. Create or manage the local PPQ account used for chat, funding, auto-topup, and managed API keys.";
                    #[cfg(not(feature = "direct_digital_payments"))]
                    const PPQ_HEADER_COPY: &str = "Connect an existing PPQ account by importing your Credit ID and managing your API keys.";
                    rsx! {
                        p { class: "mt-1 text-sm text-muted-foreground", "{PPQ_HEADER_COPY}" }
                    }
                }
            }

            if let Some(account) = ppq_account.clone() {
                div { class: "grid gap-4 md:grid-cols-2",
                    InfoCard {
                        title: "Credit ID".to_string(),
                        value: account.credit_id.clone(),
                        subtle: active_key_id
                            .as_ref()
                            .map(|id| format!("Active chat key: {}", id))
                            .unwrap_or_else(|| "Active chat key: account default".to_string()),
                    }
                    InfoCard {
                        title: "Balance".to_string(),
                        value: balance
                            .read()
                            .as_ref()
                            .and_then(|item| item.amount.map(|amount| format!("{:.4} {}", amount, item.currency)))
                            .unwrap_or_else(|| "Unknown".to_string()),
                        subtle: if *balance_loading.read() {
                            "Refreshing balance...".to_string()
                        } else {
                            "Refresh to query PPQ credits/balance".to_string()
                        },
                    }
                }

                div { class: "flex flex-wrap gap-3",
                    button {
                        class: "rounded-lg bg-primary px-4 py-2 text-sm font-medium text-primary-foreground transition hover:bg-primary/90 disabled:opacity-60",
                        disabled: *account_action_loading.read() || *is_saving.read(),
                        onclick: move |_| {
                            let fallback_key = state.read().ppq_account.as_ref().map(|a| {
                                a.managed_api_key
                                    .as_deref()
                                    .filter(|k| !k.trim().is_empty())
                                    .unwrap_or(a.api_key.as_str())
                                    .trim()
                                    .to_string()
                            });
                            load_balance(
                                balance,
                                balance_loading,
                                balance_error,
                                refresh_balance_credit_id.clone(),
                                fallback_key,
                                None,
                            );
                        },
                        "Refresh Balance"
                    }
                    button {
                        class: "rounded-lg border border-border px-4 py-2 text-sm transition hover:bg-accent disabled:opacity-60",
                        disabled: *account_action_loading.read() || *is_saving.read(),
                        onclick: move |_| {
                            load_api_keys(
                                api_keys,
                                keys_loading,
                                keys_error,
                                refresh_keys_credit_id.clone(),
                                None,
                            );
                        },
                        "Refresh Keys"
                    }
                    {
                        #[cfg(feature = "direct_digital_payments")]
                        {
                            rsx! {
                                button {
                                    class: "rounded-lg border border-border px-4 py-2 text-sm transition hover:bg-accent disabled:opacity-60",
                                    disabled: *account_action_loading.read() || *is_saving.read(),
                                    onclick: move |_| {
                                        load_nwc(
                                            nwc,
                                            nwc_loading,
                                            nwc_error,
                                            refresh_nwc_credit_id.clone(),
                                            None,
                                        );
                                    },
                                    "Refresh NWC"
                                }
                            }
                        }
                        #[cfg(not(feature = "direct_digital_payments"))]
                        {
                            rsx! {}
                        }
                    }
                    button {
                        class: "rounded-lg border border-border px-4 py-2 text-sm transition hover:bg-accent disabled:opacity-60",
                        disabled: *account_action_loading.read() || *is_saving.read(),
                        onclick: move |_| {
                            let next = !*show_import_form.read();
                            show_import_form.set(next);
                        },
                        if *show_import_form.read() { "Cancel Import" } else { "Import / Replace Credit ID" }
                    }
                }

                if *show_import_form.read() {
                    PpqImportForm {
                        replace_mode: true,
                        on_imported: move |account: PpqAccountState| {
                            show_import_form.set(false);
                            let mut next_state = state.read().clone();
                            next_state.ppq_account = Some(account);
                            save.call((next_state, None));
                        },
                    }
                }
            } else {
                div { class: "space-y-4",
                    div { class: "rounded-xl border border-dashed border-border bg-background p-5 text-sm text-muted-foreground space-y-3",
                        p { "No PPQ account is configured on this device yet." }
                        {
                            #[cfg(feature = "direct_digital_payments")]
                            {
                                rsx! {
                                    p { "Create one here to use the built-in default provider, import an existing PPQ Credit ID below, or skip PPQ and keep using your own custom OpenAI-compatible provider below." }
                                    button {
                                        class: "rounded-lg bg-primary px-4 py-2 text-sm font-medium text-primary-foreground transition hover:bg-primary/90 disabled:opacity-60",
                                        disabled: *account_action_loading.read() || *is_saving.read() || !provider_state_ready,
                                        onclick: move |_| {
                                            if *account_action_loading.read() {
                                                return;
                                            }
                                            account_action_loading.set(true);
                                            save_error.set(None);
                                            spawn(async move {
                                                match ppq::create_account().await {
                                                    Ok(created_account) => {
                                                        let mut next_state = state.read().clone();
                                                        next_state.ppq_account = Some(PpqAccountState {
                                                            credit_id: created_account.credit_id,
                                                            api_key: created_account.api_key,
                                                            managed_api_key: None,
                                                            active_api_key_id: None,
                                                        });
                                                        save.call((next_state, None));
                                                    }
                                                    Err(err) => save_error.set(Some(err)),
                                                }
                                                account_action_loading.set(false);
                                            });
                                        },
                                        if *account_action_loading.read() { "Creating PPQ Account..." } else { "Create PPQ Account" }
                                    }
                                }
                            }
                            #[cfg(not(feature = "direct_digital_payments"))]
                            {
                                rsx! {
                                    p { "Import an existing PPQ Credit ID below to connect your account, or configure your own custom OpenAI-compatible provider below." }
                                }
                            }
                        }
                    }
                    PpqImportForm {
                        replace_mode: false,
                        on_imported: move |account: PpqAccountState| {
                            let mut next_state = state.read().clone();
                            next_state.ppq_account = Some(account);
                            save.call((next_state, None));
                        },
                    }
                }
            }

            if let Some(err) = save_error.read().as_ref() {
                p { class: "text-sm text-red-600 dark:text-red-400", "{err}" }
            }

            if let Some(account) = ppq_account.clone() {
                {
                    #[cfg(feature = "direct_digital_payments")]
                    {
                        rsx! {
                            div { class: "rounded-xl border border-border p-4 space-y-4",
                                h4 { class: "font-medium text-foreground", "Deposit Funds" }
                    p { class: "text-sm text-muted-foreground",
                        "Choose a payment rail below to top up PPQ credits. Pending invoices auto-refresh every 3 seconds until settled."
                    }
                    div { class: "flex flex-wrap gap-2",
                        for rail in PPQ_TOPUP_METHODS {
                            {
                                let is_selected = topup_method.read().as_str() == rail.id;
                                rsx! {
                                    button {
                                        key: "{rail.id}",
                                        r#type: "button",
                                        disabled: *topup_loading.read(),
                                        class: if is_selected {
                                            "inline-flex items-center gap-1.5 rounded-full bg-primary px-3 py-1.5 text-xs font-semibold text-primary-foreground cursor-pointer"
                                        } else {
                                            "inline-flex items-center gap-1.5 rounded-full border border-border bg-background px-3 py-1.5 text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent cursor-pointer"
                                        },
                                        onclick: move |_| {
                                            topup_method.set(rail.id.to_string());
                                            topup_currency.set(rail.default_currency.to_string());
                                        },
                                        "{rail.label}"
                                        if let Some(badge) = rail.bonus_badge {
                                            span { class: "rounded-full bg-emerald-500/20 px-1.5 py-0.5 text-[10px] font-bold text-emerald-700 dark:text-emerald-300",
                                                "{badge}"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    div { class: "grid gap-4 md:grid-cols-2",
                        label { class: "space-y-2",
                            span { class: "text-sm font-medium text-foreground", "Amount" }
                            input {
                                class: "h-10 w-full rounded-lg border border-border bg-background px-3 text-sm",
                                value: "{topup_amount}",
                                disabled: *topup_loading.read(),
                                oninput: move |evt| topup_amount.set(evt.value()),
                            }
                        }
                        label { class: "space-y-2",
                            span { class: "text-sm font-medium text-foreground", "Currency" }
                            input {
                                class: "h-10 w-full rounded-lg border border-border bg-background px-3 text-sm",
                                value: "{topup_currency}",
                                disabled: *topup_loading.read(),
                                oninput: move |evt| topup_currency.set(evt.value().to_uppercase()),
                            }
                        }
                    }
                    p { class: "text-xs text-muted-foreground", "Supported currencies: USD, BTC, SATS. Lightning deposits include a 5% PPQ bonus." }
                    div { class: "flex flex-wrap gap-3",
                        button {
                            r#type: "button",
                            class: "rounded-lg bg-primary px-4 py-2 text-sm font-medium text-primary-foreground transition hover:bg-primary/90 disabled:opacity-60 cursor-pointer",
                            disabled: *topup_loading.read(),
                            onclick: move |_| {
                                let amount = match parse_optional_f64(&topup_amount.read()) {
                                    Ok(Some(amount)) => amount,
                                    Ok(None) => 0.0,
                                    Err(_) => {
                                        topup_error.set(Some("Topup amount must be a valid number".to_string()));
                                        return;
                                    }
                                };
                                if amount <= 0.0 {
                                    topup_error.set(Some("Topup amount must be greater than 0".to_string()));
                                    return;
                                }
                                if create_topup_api_key.trim().is_empty() {
                                    topup_error.set(Some("PPQ account is missing an API key".to_string()));
                                    return;
                                }
                                topup_loading.set(true);
                                topup_error.set(None);
                                topup_settled_notice.set(None);
                                let method = topup_method.read().clone();
                                let currency = topup_currency.read().trim().to_uppercase();
                                let api_key = create_topup_api_key.clone();
                                let credit_id = create_topup_credit_id.clone();
                                let account_key = crate::stores::ai_chat_store::current_account_key();
                                spawn(async move {
                                    match ppq::create_topup_invoice(&api_key, &method, amount, &currency).await {
                                        Ok(invoice) => {
                                            save_pending_ppq_invoice(&account_key, &invoice);
                                            topup_poll_paused.set(false);
                                            topup_invoice.set(Some(invoice));
                                            load_balance(
                                                balance,
                                                balance_loading,
                                                balance_error,
                                                credit_id,
                                                Some(api_key),
                                                None,
                                            );
                                        }
                                        Err(err) => topup_error.set(Some(err)),
                                    }
                                    topup_loading.set(false);
                                });
                            },
                            if *topup_loading.read() { "Creating Invoice..." } else { "Create Invoice" }
                        }
                        button {
                            r#type: "button",
                            class: "rounded-lg border border-border px-4 py-2 text-sm transition hover:bg-accent disabled:opacity-60 cursor-pointer",
                            disabled: *topup_loading.read() || topup_invoice.read().is_none(),
                            onclick: move |_| {
                                let Some(invoice_id) = topup_invoice.read().as_ref().map(|invoice| invoice.invoice_id.clone()) else {
                                    return;
                                };
                                if invoice_id.is_empty() {
                                    topup_error.set(Some("Current invoice has no invoice id".to_string()));
                                    return;
                                }
                                topup_loading.set(true);
                                topup_poll_paused.set(false);
                                let api_key = refresh_topup_api_key.clone();
                                let credit_id = refresh_topup_credit_id.clone();
                                let account_key = crate::stores::ai_chat_store::current_account_key();
                                spawn(async move {
                                    match ppq::get_topup_status(&api_key, &invoice_id).await {
                                        Ok(invoice) => {
                                            if invoice.is_settled() {
                                                clear_pending_ppq_invoice(&account_key);
                                                topup_invoice.set(None);
                                                topup_settled_notice.set(Some("Payment settled! Balance refreshed.".to_string()));
                                            } else {
                                                save_pending_ppq_invoice(&account_key, &invoice);
                                                topup_invoice.set(Some(invoice));
                                            }
                                            load_balance(
                                                balance,
                                                balance_loading,
                                                balance_error,
                                                credit_id,
                                                Some(api_key),
                                                None,
                                            );
                                        }
                                        Err(err) => topup_error.set(Some(err)),
                                    }
                                    topup_loading.set(false);
                                });
                            },
                            "Refresh Invoice Status"
                        }
                        if topup_invoice.read().is_some() {
                            button {
                                r#type: "button",
                                class: "rounded-lg border border-border px-3 py-2 text-xs text-muted-foreground hover:bg-accent transition cursor-pointer",
                                onclick: move |_| {
                                    let account_key = crate::stores::ai_chat_store::current_account_key();
                                    clear_pending_ppq_invoice(&account_key);
                                    topup_invoice.set(None);
                                    topup_poll_paused.set(false);
                                    topup_error.set(None);
                                },
                                "Dismiss Invoice"
                            }
                        }
                    }
                    if let Some(msg) = topup_settled_notice.read().as_ref() {
                        p { class: "text-sm text-emerald-600 dark:text-emerald-400", "{msg}" }
                    }
                    if let Some(err) = topup_error.read().as_ref() {
                        p { class: "text-sm text-red-600 dark:text-red-400", "{err}" }
                    }
                    if let Some(invoice) = topup_invoice.read().as_ref() {
                        InvoiceCard { invoice: invoice.clone() }
                    }
                }

                            div { class: "rounded-xl border border-border p-4 space-y-4",
                                h4 { class: "font-medium text-foreground", "NWC Auto-Topup" }
                    p { class: "text-sm text-muted-foreground",
                        "Connect PPQ auto-topup to your site-wide Nostr Wallet Connect wallet, or paste a wallet URI manually if you want PPQ to use a different wallet."
                    }
                    div { class: "rounded-lg bg-muted/60 p-3 text-sm space-y-2",
                        p { class: "font-medium text-foreground", "Site Wallet" }
                        p {
                            class: "text-muted-foreground",
                            match main_nwc_status {
                                nwc_store::ConnectionStatus::Connected => "A site-wide NWC wallet is connected and available to reuse.".to_string(),
                                nwc_store::ConnectionStatus::Connecting => "The site-wide NWC wallet is connecting.".to_string(),
                                nwc_store::ConnectionStatus::Error(ref err) => format!("The site-wide NWC wallet is in an error state: {}", err),
                                nwc_store::ConnectionStatus::Disconnected => "No site-wide NWC wallet is connected right now.".to_string(),
                            }
                        }
                        if let Some(uri) = main_nwc_uri.as_ref() {
                            p { class: "break-all text-xs text-muted-foreground", "{redact_nwc_uri_for_display(uri)}" }
                        }
                        button {
                            class: if main_nwc_uri.is_some() && !*nwc_loading.read() {
                                "rounded-lg border border-border px-4 py-2 text-sm transition hover:bg-accent"
                            } else {
                                "rounded-lg border border-border px-4 py-2 text-sm opacity-60 cursor-not-allowed"
                            },
                            disabled: main_nwc_uri.is_none() || *nwc_loading.read(),
                            onclick: move |_| {
                                if nwc_store::current_nwc_uri().is_some() {
                                    nwc_url.set(ZeroizeString::default());
                                    use_site_wallet.set(true);
                                    nwc_error.set(None);
                                }
                            },
                            if *use_site_wallet.read() {
                                "Site Wallet Selected (Secret Hidden)"
                            } else {
                                "Use Connected Site Wallet"
                            }
                        }
                    }
                    div { class: "grid gap-4 md:grid-cols-3",
                        label { class: "space-y-2 md:col-span-3",
                            span { class: "text-sm font-medium text-foreground", "NWC URL" }
                            input {
                                r#type: "password",
                                autocomplete: "off",
                                placeholder: if *use_site_wallet.read() {
                                    "Using connected site wallet (secret hidden)"
                                } else {
                                    "nostr+walletconnect://..."
                                },
                                class: "h-10 w-full rounded-lg border border-border bg-background px-3 text-sm",
                                value: "{nwc_url}",
                                disabled: *nwc_loading.read(),
                                oninput: move |evt| {
                                    use_site_wallet.set(false);
                                    nwc_url.set(ZeroizeString::from(evt.value()));
                                },
                            }
                        }
                        label { class: "space-y-2",
                            span { class: "text-sm font-medium text-foreground", "Threshold USD" }
                            input {
                                class: "h-10 w-full rounded-lg border border-border bg-background px-3 text-sm",
                                value: "{nwc_threshold}",
                                disabled: *nwc_loading.read(),
                                oninput: move |evt| nwc_threshold.set(evt.value()),
                            }
                        }
                        label { class: "space-y-2",
                            span { class: "text-sm font-medium text-foreground", "Topup USD" }
                            input {
                                class: "h-10 w-full rounded-lg border border-border bg-background px-3 text-sm",
                                value: "{nwc_topup_amount}",
                                disabled: *nwc_loading.read(),
                                oninput: move |evt| nwc_topup_amount.set(evt.value()),
                            }
                        }
                    }
                    div { class: "flex flex-wrap gap-3",
                        button {
                            class: "rounded-lg bg-primary px-4 py-2 text-sm font-medium text-primary-foreground transition hover:bg-primary/90 disabled:opacity-60",
                            disabled: *nwc_loading.read(),
                            onclick: move |_| {
                                let nwc_url_value = if *use_site_wallet.peek() {
                                    ZeroizeString::from(
                                        nwc_store::current_nwc_uri()
                                            .map(|s| s.trim().to_string())
                                            .unwrap_or_default(),
                                    )
                                } else {
                                    ZeroizeString::from(nwc_url.peek().trim().to_string())
                                };
                                if nwc_url_value.is_empty() {
                                    nwc_error.set(Some("NWC URL is required".to_string()));
                                    return;
                                }
                                nwc_loading.set(true);
                                nwc_error.set(None);
                                let threshold_usd = match parse_optional_f64(&nwc_threshold.read()) {
                                    Ok(value) => value,
                                    Err(_) => {
                                        nwc_loading.set(false);
                                        nwc_error.set(Some("Threshold USD must be a valid number".to_string()));
                                        return;
                                    }
                                };
                                let topup_amount_usd = match parse_optional_f64(&nwc_topup_amount.read()) {
                                    Ok(value) => value,
                                    Err(_) => {
                                        nwc_loading.set(false);
                                        nwc_error.set(Some("Topup USD must be a valid number".to_string()));
                                        return;
                                    }
                                };
                                let credit_id = connect_nwc_credit_id.clone();
                                spawn(async move {
                                    match ppq::connect_nwc_auto_topup(&credit_id, &nwc_url_value, threshold_usd, topup_amount_usd).await {
                                        Ok(next_nwc) => {
                                            nwc.set(Some(next_nwc));
                                            nwc_url.set(ZeroizeString::default());
                                            use_site_wallet.set(false);
                                        }
                                        Err(err) => nwc_error.set(Some(err)),
                                    }
                                    nwc_loading.set(false);
                                });
                            },
                            if *nwc_loading.read() { "Saving..." } else { "Connect / Update" }
                        }
                        button {
                            class: "rounded-lg border border-border px-4 py-2 text-sm transition hover:bg-accent disabled:opacity-60",
                            disabled: *nwc_loading.read() || nwc.read().is_none(),
                            onclick: move |_| {
                                nwc_loading.set(true);
                                nwc_error.set(None);
                                let credit_id = disconnect_nwc_credit_id.clone();
                                spawn(async move {
                                    match ppq::disconnect_nwc_auto_topup(&credit_id).await {
                                        Ok(()) => nwc.set(None),
                                        Err(err) => nwc_error.set(Some(err)),
                                    }
                                    nwc_loading.set(false);
                                });
                            },
                            "Disconnect"
                        }
                    }
                    if let Some(err) = nwc_error.read().as_ref() {
                        p { class: "text-sm text-red-600 dark:text-red-400", "{err}" }
                    }
                    if let Some(nwc_state) = nwc.read().as_ref() {
                        div { class: "rounded-lg bg-muted/60 p-3 text-sm space-y-1",
                            p { class: "font-medium text-foreground", "Connected" }
                            p {
                                "Threshold: "
                                {nwc_state
                                    .threshold_usd
                                    .map(|value| format!("${:.2}", value))
                                    .unwrap_or_else(|| "Unknown".to_string())}
                            }
                            p {
                                "Topup amount: "
                                {nwc_state
                                    .topup_amount_usd
                                    .map(|value| format!("${:.2}", value))
                                    .unwrap_or_else(|| "Unknown".to_string())}
                            }
                            if let Some(url) = nwc_state.nwc_url.as_ref() {
                                p { class: "break-all text-muted-foreground", "{redact_nwc_uri_for_display(url)}" }
                            }
                        }
                    }
                }
                        }
                    }
                    #[cfg(not(feature = "direct_digital_payments"))]
                    {
                        rsx! {
                            p { class: "text-xs text-muted-foreground",
                                "Manage credits and billing directly in your PPQ account, then manage or activate your API keys below."
                            }
                        }
                    }
                }

                div { class: "rounded-xl border border-border p-4 space-y-4",
                    h4 { class: "font-medium text-foreground", "Managed PPQ API Keys" }
                    p { class: "text-sm text-muted-foreground",
                        "Create, edit, revoke, and activate managed PPQ API keys. The original PPQ account key created during onboarding is used by default and is not listed here unless you create additional managed keys."
                    }
                    div { class: "grid gap-4 md:grid-cols-2",
                        label { class: "space-y-2",
                            span { class: "text-sm font-medium text-foreground", "Key Name" }
                            input {
                                class: "h-10 w-full rounded-lg border border-border bg-background px-3 text-sm",
                                value: "{key_name}",
                                disabled: *key_form_loading.read(),
                                oninput: move |evt| key_name.set(evt.value()),
                            }
                        }
                        label { class: "space-y-2",
                            span { class: "text-sm font-medium text-foreground", "Usage Limit USD" }
                            input {
                                class: "h-10 w-full rounded-lg border border-border bg-background px-3 text-sm",
                                value: "{key_usage_limit}",
                                disabled: *key_form_loading.read(),
                                oninput: move |evt| key_usage_limit.set(evt.value()),
                            }
                        }
                        label { class: "space-y-2",
                            span { class: "text-sm font-medium text-foreground", "Reset Period" }
                            select {
                                class: "h-10 w-full rounded-lg border border-border bg-background px-3 text-sm",
                                value: "{key_reset_period}",
                                disabled: *key_form_loading.read(),
                                onchange: move |evt| key_reset_period.set(evt.value()),
                                option { value: "", "None" }
                                option { value: "daily", "Daily" }
                                option { value: "weekly", "Weekly" }
                                option { value: "monthly", "Monthly" }
                            }
                        }
                        label { class: "space-y-2",
                            span { class: "text-sm font-medium text-foreground", "Expire At (ISO 8601)" }
                            input {
                                class: "h-10 w-full rounded-lg border border-border bg-background px-3 text-sm",
                                placeholder: "2027-01-01T00:00:00Z",
                                value: "{key_expire_at}",
                                disabled: *key_form_loading.read(),
                                oninput: move |evt| key_expire_at.set(evt.value()),
                            }
                        }
                    }
                    if let Some(err) = key_form_error.read().as_ref() {
                        p { class: "text-sm text-red-600 dark:text-red-400", "{err}" }
                    }
                    div { class: "flex flex-wrap gap-3",
                        button {
                            class: "rounded-lg bg-primary px-4 py-2 text-sm font-medium text-primary-foreground transition hover:bg-primary/90 disabled:opacity-60",
                            disabled: *key_form_loading.read(),
                            onclick: move |_| {
                                let name = key_name.read().trim().to_string();
                                if name.is_empty() {
                                    key_form_error.set(Some("Key name is required".to_string()));
                                    return;
                                }
                                let usage_limit_usd = match parse_optional_f64(&key_usage_limit.read()) {
                                    Ok(value) => value,
                                    Err(_) => {
                                        key_form_error.set(Some("Usage limit USD must be a valid number".to_string()));
                                        return;
                                    }
                                };
                                let reset_period = empty_to_none(key_reset_period.read().clone());
                                if usage_limit_usd.is_none() && reset_period.is_some() {
                                    key_form_error.set(Some("Reset period requires a usage limit".to_string()));
                                    return;
                                }
                                key_form_error.set(None);
                                key_form_loading.set(true);
                                let credit_id = key_form_credit_id.clone();
                                let editing = editing_key_id.read().clone();
                                let input = PpqApiKeyInput {
                                    name,
                                    usage_limit_usd,
                                    reset_period,
                                    expire_at: empty_to_none(key_expire_at.read().clone()),
                                };
                                spawn(async move {
                                    let result = if let Some(key_id) = editing.as_deref() {
                                        ppq::update_api_key(&credit_id, key_id, &input).await
                                    } else {
                                        ppq::create_api_key(&credit_id, &input).await
                                    };
                                    match result {
                                        Ok(created_or_updated) => {
                                            editing_key_id.set(None);
                                            key_name.set(String::new());
                                            key_usage_limit.set(String::new());
                                            key_reset_period.set(String::new());
                                            key_expire_at.set(String::new());
                                            load_api_keys(
                                                api_keys,
                                                keys_loading,
                                                keys_error,
                                                credit_id.clone(),
                                                None,
                                            );
                                            if created_or_updated.api_key.is_some() {
                                                set_active_ppq_key(sync, created_or_updated.id.clone(), created_or_updated.api_key.clone().unwrap_or_default());
                                            }
                                        }
                                        Err(err) => key_form_error.set(Some(err)),
                                    }
                                    key_form_loading.set(false);
                                });
                            },
                            if *key_form_loading.read() {
                                "Saving Key..."
                            } else if editing_key_id.read().is_some() {
                                "Save Key"
                            } else {
                                "Create Key"
                            }
                        }
                        if editing_key_id.read().is_some() {
                            button {
                                class: "rounded-lg border border-border px-4 py-2 text-sm transition hover:bg-accent",
                                disabled: *key_form_loading.read(),
                                onclick: move |_| {
                                    editing_key_id.set(None);
                                    key_name.set(String::new());
                                    key_usage_limit.set(String::new());
                                    key_reset_period.set(String::new());
                                    key_expire_at.set(String::new());
                                    key_form_error.set(None);
                                },
                                "Cancel Edit"
                            }
                        }
                    }
                    if let Some(err) = keys_error.read().as_ref() {
                        p { class: "text-sm text-red-600 dark:text-red-400", "{err}" }
                    }
                    if api_keys_list.is_empty() {
                        p { class: "text-sm text-muted-foreground",
                            if *keys_loading.read() { "Loading keys..." } else { "No managed PPQ API keys yet." }
                        }
                    } else {
                        div { class: "space-y-3",
                            for key in api_keys_list {
                                {
                                    let is_active = active_key_id.as_deref() == Some(key.id.as_str());
                                    let key_clone = key.clone();
                                    let key_for_edit = key.clone();
                                    let key_credit_id_for_use = account.credit_id.clone();
                                    let key_credit_id_for_revoke = account.credit_id.clone();
                                    let active_key_id_for_revoke = active_key_id.clone();
                                    rsx! {
                                        div { key: "{key.id}", class: "rounded-lg border border-border p-3 space-y-3",
                                            div { class: "flex flex-wrap items-start justify-between gap-3",
                                                div {
                                                    div { class: "flex items-center gap-2",
                                                        p { class: "font-medium text-foreground", "{key.name}" }
                                                        if is_active {
                                                            span { class: "rounded-full bg-primary/10 px-2 py-0.5 text-xs font-medium text-primary", "Active for Chat" }
                                                        }
                                                        if key.deleted_at.is_some() {
                                                            span { class: "rounded-full bg-red-500/10 px-2 py-0.5 text-xs font-medium text-red-600 dark:text-red-400", "Revoked" }
                                                        }
                                                    }
                                                    p { class: "text-xs text-muted-foreground break-all", "{key.id}" }
                                                    p { class: "text-xs text-muted-foreground",
                                                        "Limit: "
                                                        {key
                                                            .usage_limit_usd
                                                            .map(|value| format!("${:.2}", value))
                                                            .unwrap_or_else(|| "Unlimited".to_string())}
                                                        " · Reset: "
                                                        {key.reset_period.clone().unwrap_or_else(|| "None".to_string())}
                                                    }
                                                    p { class: "text-xs text-muted-foreground",
                                                        "Current period: "
                                                        {key
                                                            .current_period_usage_usd
                                                            .map(|value| format!("${:.2}", value))
                                                            .unwrap_or_else(|| "$0.00".to_string())}
                                                        " · All time: "
                                                        {key
                                                            .total_usage_all_time_usd
                                                            .map(|value| format!("${:.2}", value))
                                                            .unwrap_or_else(|| "$0.00".to_string())}
                                                    }
                                                }
                                                div { class: "flex flex-wrap gap-2",
                                                    button {
                                                        class: "rounded-lg border border-border px-3 py-2 text-xs transition hover:bg-accent disabled:opacity-60",
                                                        disabled: key.deleted_at.is_some() || *is_saving.read(),
                                                        onclick: move |_| {
                                                            let credit_id = key_credit_id_for_use.clone();
                                                            let key_id = key_clone.id.clone();
                                                            let session_gen = crate::stores::auth_store::session_generation();
                                                            let req_gen = request_generation.current();
                                                            keys_error.set(None);
                                                            is_saving.set(true);
                                                            spawn(async move {
                                                                match ppq::get_api_key(&credit_id, &key_id, true).await {
                                                                    Ok(full_key) => {
                                                                        if !crate::stores::auth_store::session_current(session_gen)
                                                                            || request_generation.is_stale(req_gen)
                                                                        {
                                                                            return;
                                                                        }
                                                                        if let Some(api_key) = full_key.api_key.as_ref() {
                                                                            set_active_ppq_key(sync, full_key.id.clone(), api_key.clone());
                                                                        } else {
                                                                            is_saving.set(false);
                                                                            keys_error.set(Some("PPQ did not return the full API key for this key id".to_string()));
                                                                        }
                                                                    }
                                                                    Err(err) => {
                                                                        if !crate::stores::auth_store::session_current(session_gen)
                                                                            || request_generation.is_stale(req_gen)
                                                                        {
                                                                            return;
                                                                        }
                                                                        is_saving.set(false);
                                                                        keys_error.set(Some(err));
                                                                    }
                                                                }
                                                            });
                                                        },
                                                        "Use for Chat"
                                                    }
                                                    button {
                                                        class: "rounded-lg border border-border px-3 py-2 text-xs transition hover:bg-accent disabled:opacity-60",
                                                        disabled: key.deleted_at.is_some(),
                                                        onclick: move |_| {
                                                            editing_key_id.set(Some(key_for_edit.id.clone()));
                                                            key_name.set(key_for_edit.name.clone());
                                                            key_usage_limit.set(key_for_edit.usage_limit_usd.map(|value| value.to_string()).unwrap_or_default());
                                                            key_reset_period.set(key_for_edit.reset_period.clone().unwrap_or_default());
                                                            key_expire_at.set(key_for_edit.expire_at.clone().unwrap_or_default());
                                                            key_form_error.set(None);
                                                        },
                                                        "Edit"
                                                    }
                                                    button {
                                                        class: "rounded-lg border border-red-500/20 px-3 py-2 text-xs text-red-600 transition hover:bg-red-500/10 dark:text-red-400 disabled:opacity-60",
                                                        disabled: key.deleted_at.is_some(),
                                                        onclick: move |_| {
                                                            let credit_id = key_credit_id_for_revoke.clone();
                                                            let key_id = key.id.clone();
                                                            let active_key_id_for_revoke = active_key_id_for_revoke.clone();
                                                            spawn(async move {
                                                                match ppq::delete_api_key(&credit_id, &key_id).await {
                                                                    Ok(()) => {
                                                                        if active_key_id_for_revoke.as_deref() == Some(key_id.as_str()) {
                                                                            clear_active_ppq_key(sync);
                                                                        }
                                                                        load_api_keys(
                                                                            api_keys,
                                                                            keys_loading,
                                                                            keys_error,
                                                                            credit_id,
                                                                            None,
                                                                        );
                                                                    }
                                                                    Err(err) => keys_error.set(Some(err)),
                                                                }
                                                            });
                                                        },
                                                        "Revoke"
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
    }
}

#[component]
fn InfoCard(title: String, value: String, subtle: String) -> Element {
    rsx! {
        div { class: "rounded-xl border border-border bg-background p-4",
            p { class: "text-xs uppercase tracking-wide text-muted-foreground", "{title}" }
            p { class: "mt-2 break-all text-sm font-medium text-foreground", "{value}" }
            p { class: "mt-1 text-xs text-muted-foreground", "{subtle}" }
        }
    }
}

/// The account's outstanding top-up invoice: what it is for, and — as every
/// Lightning invoice is shown — the QR code and the ways to pay it.
#[cfg(feature = "direct_digital_payments")]
#[component]
fn InvoiceCard(invoice: PpqTopupInvoice) -> Element {
    let payment_request = invoice
        .payment_request
        .as_deref()
        .map(str::trim)
        .filter(|payment_request| !payment_request.is_empty())
        .map(str::to_uppercase);
    let mut action_error = use_signal(|| None::<String>);

    rsx! {
        div { class: "rounded-lg bg-muted/60 p-3 text-sm space-y-2",
            p { class: "font-medium text-foreground", "Current Invoice" }
            p { class: "break-all", "Invoice ID: {invoice.invoice_id}" }
            if let Some(status) = invoice.status.as_ref() {
                p { "Status: {status}" }
            }
            if let Some(address) = invoice.address.as_ref() {
                p { class: "break-all", "Address: {address}" }
            }
            if let Some(amount) = invoice.amount {
                p { "Amount: {amount}" }
            }
            if let Some(currency) = invoice.currency.as_ref() {
                p { "Currency: {currency}" }
            }
            if let Some(payment_request) = payment_request.as_ref() {
                LightningInvoicePanel {
                    invoice: payment_request.clone(),
                    on_failed: move |error| action_error.set(Some(error)),
                }
            }
            if let Some(error) = action_error.read().as_ref() {
                p { class: "text-xs text-red-600 dark:text-red-400 break-all", "{error}" }
            }
            details {
                summary { class: "cursor-pointer text-xs text-muted-foreground", "Raw response" }
                pre { class: "mt-2 overflow-x-auto rounded-lg bg-background p-3 text-xs text-muted-foreground", "{invoice.raw_json}" }
            }
        }
    }
}

fn load_balance(
    mut balance: Signal<Option<PpqBalance>>,
    mut balance_loading: Signal<bool>,
    mut balance_error: Signal<Option<String>>,
    credit_id: String,
    fallback_api_key: Option<String>,
    request_generation: Option<(StaleGuard, u64)>,
) {
    balance_loading.set(true);
    balance_error.set(None);
    spawn(async move {
        let current = || {
            request_generation
                .as_ref()
                .is_none_or(|(signal, generation)| signal.current() == *generation)
        };
        let res = if !credit_id.trim().is_empty() {
            ppq::get_balance(&credit_id).await
        } else if let Some(ref key) = fallback_api_key
            && !key.trim().is_empty()
        {
            ppq::get_balance_with_api_key(key).await
        } else {
            Err("No PPQ Credit ID or API key available".to_string())
        };
        match res {
            Ok(next_balance) => {
                if current() {
                    balance.set(Some(next_balance));
                }
            }
            Err(err) => {
                if current() {
                    balance_error.set(Some(err));
                }
            }
        }
        if current() {
            balance_loading.set(false);
        }
    });
}

fn load_api_keys(
    mut api_keys: Signal<Vec<PpqApiKey>>,
    mut keys_loading: Signal<bool>,
    mut keys_error: Signal<Option<String>>,
    credit_id: String,
    request_generation: Option<(StaleGuard, u64)>,
) {
    keys_loading.set(true);
    keys_error.set(None);
    spawn(async move {
        let current = || {
            request_generation
                .as_ref()
                .is_none_or(|(signal, generation)| signal.current() == *generation)
        };
        match ppq::list_api_keys(&credit_id).await {
            Ok(keys) => {
                if current() {
                    api_keys.set(keys);
                }
            }
            Err(err) => {
                if current() {
                    keys_error.set(Some(err));
                }
            }
        }
        if current() {
            keys_loading.set(false);
        }
    });
}

#[cfg(feature = "direct_digital_payments")]
fn load_nwc(
    mut nwc: Signal<Option<PpqNwcAutoTopup>>,
    mut nwc_loading: Signal<bool>,
    mut nwc_error: Signal<Option<String>>,
    credit_id: String,
    request_generation: Option<(StaleGuard, u64)>,
) {
    nwc_loading.set(true);
    nwc_error.set(None);
    spawn(async move {
        let current = || {
            request_generation
                .as_ref()
                .is_none_or(|(signal, generation)| signal.current() == *generation)
        };
        match ppq::get_nwc_auto_topup(&credit_id).await {
            Ok(next_nwc) => {
                if current() {
                    nwc.set(next_nwc);
                }
            }
            Err(err) => {
                if current() {
                    nwc_error.set(Some(err));
                }
            }
        }
        if current() {
            nwc_loading.set(false);
        }
    });
}


/// Make `api_key` the one the account uses, and save.
fn set_active_ppq_key(sync: ProviderStateSync, key_id: String, api_key: String) {
    let mut next_state = sync.state.peek().clone();
    let Some(account) = next_state.ppq_account.as_mut() else {
        let mut is_saving = sync.is_saving;
        is_saving.set(false);
        let mut save_error = sync.save_error;
        save_error.set(Some("PPQ account is not configured".to_string()));
        return;
    };
    account.active_api_key_id = Some(key_id);
    account.managed_api_key = Some(api_key);
    sync.save.call((next_state, None));
}

/// Go back to the account's own key, and save.
fn clear_active_ppq_key(sync: ProviderStateSync) {
    let mut next_state = sync.state.peek().clone();
    let Some(account) = next_state.ppq_account.as_mut() else {
        return;
    };
    account.active_api_key_id = None;
    account.managed_api_key = None;
    sync.save.call((next_state, None));
}

fn parse_optional_f64(input: &str) -> Result<Option<f64>, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        Ok(None)
    } else {
        let value = trimmed
            .parse::<f64>()
            .map_err(|_| "value must be a valid number".to_string())?;
        if value.is_finite() {
            Ok(Some(value))
        } else {
            Err("non-finite float".to_string())
        }
    }
}

fn empty_to_none(input: String) -> Option<String> {
    let trimmed = input.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use super::redact_nwc_uri_for_display;

    #[test]
    fn redacts_nwc_secret_and_shows_only_pubkey_prefix_and_relay_host() {
        let secret = "deadbeef0123456789abcdef0123456789abcdef0123456789abcdef01234567";
        let pubkey = "11223344556677889900aabbccddeeff11223344556677889900aabbccddeeff";
        let uri = format!(
            "nostr+walletconnect://{pubkey}?relay=wss%3A%2F%2Frelay.wallet.example%2Fv1&secret={secret}&lud16=user%40wallet.example"
        );
        let summary = redact_nwc_uri_for_display(&uri);
        assert!(
            !summary.contains(secret),
            "secret must never appear in display summary: {summary}"
        );
        assert!(
            !summary.contains("secret="),
            "secret= query parameter must be stripped: {summary}"
        );
        assert!(
            summary.contains("11223344") && summary.contains("ddeeff"),
            "abbreviated pubkey should be shown: {summary}"
        );
        assert!(
            summary.contains("relay.wallet.example"),
            "relay host should be shown: {summary}"
        );
        assert!(
            !summary.contains("user@wallet.example"),
            "non-relay query params should not leak: {summary}"
        );

        let invalid = redact_nwc_uri_for_display("not-a-valid-uri?secret=topsecret123");
        assert!(!invalid.contains("topsecret123"));
        assert!(invalid.contains("redacted"));
    }
}
