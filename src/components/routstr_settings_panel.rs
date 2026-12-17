use crate::platform;
use crate::services::routstr::{
    self, RoutstrBalance, RoutstrLightningInvoice, RoutstrRefundResult,
};
use crate::hooks::ProviderStateSync;
use dioxus::prelude::*;
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::hooks::use_stale_guard::StaleGuard;
use crate::components::LightningInvoicePanel;
use serde::{Deserialize, Serialize};

const ROUTSTR_PENDING_REFUND_PREFIX: &str = "nostr_blue_routstr_pending_refund_";
const ROUTSTR_PENDING_INVOICE_PREFIX: &str = "nostr_blue_routstr_pending_invoice_";
const PENDING_INVOICE_MAX_AGE_MS: u64 = 2 * 60 * 60 * 1000;
const PENDING_INVOICE_EXPIRY_GRACE_SECS: u64 = 300;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct PersistedRoutstrInvoice {
    invoice: RoutstrLightningInvoice,
    saved_at_ms: u64,
}

fn pending_refund_storage_key(account_key: &str) -> String {
    format!("{ROUTSTR_PENDING_REFUND_PREFIX}{account_key}")
}

fn pending_invoice_storage_key(purpose: &str, account_key: &str) -> String {
    format!("{ROUTSTR_PENDING_INVOICE_PREFIX}{purpose}_{account_key}")
}

fn load_pending_routstr_refund(account_key: &str) -> Option<RoutstrRefundResult> {
    let raw = platform::secure_storage::get_secret(&pending_refund_storage_key(account_key))?;
    let parsed: RoutstrRefundResult = serde_json::from_str(&raw).ok()?;
    parsed.token.as_ref().filter(|t| !t.trim().is_empty())?;
    Some(parsed)
}

async fn save_pending_routstr_refund(account_key: &str, refund: &RoutstrRefundResult) {
    if let Ok(json) = serde_json::to_string(refund)
        && let Err(e) = platform::secure_storage::set_secret_async(
            &pending_refund_storage_key(account_key),
            &json,
        )
        .await
    {
        log::warn!("Failed to persist Routstr refund token: {e}");
    }
}

async fn clear_pending_routstr_refund(account_key: &str) {
    if let Err(e) =
        platform::secure_storage::delete_secret_async(&pending_refund_storage_key(account_key))
            .await
    {
        log::warn!("Failed to clear persisted Routstr refund token: {e}");
    }
}

pub(crate) fn load_pending_routstr_invoice(
    purpose: &str,
    account_key: &str,
) -> Option<RoutstrLightningInvoice> {
    let raw =
        platform::secure_storage::get_secret(&pending_invoice_storage_key(purpose, account_key))?;
    let parsed: PersistedRoutstrInvoice = serde_json::from_str(&raw).ok()?;
    let now_ms = platform::timestamp::now_millis();
    let now_secs = now_ms / 1000;
    let too_old = now_ms.saturating_sub(parsed.saved_at_ms) > PENDING_INVOICE_MAX_AGE_MS;
    let expired_past_grace = parsed
        .invoice
        .expires_at
        .is_some_and(|exp| exp > 0 && now_secs > exp.saturating_add(PENDING_INVOICE_EXPIRY_GRACE_SECS));
    if too_old || expired_past_grace {
        return None;
    }
    Some(parsed.invoice)
}

pub(crate) async fn save_pending_routstr_invoice(
    purpose: &str,
    account_key: &str,
    invoice: &RoutstrLightningInvoice,
) {
    let record = PersistedRoutstrInvoice {
        invoice: invoice.clone(),
        saved_at_ms: platform::timestamp::now_millis(),
    };
    if let Ok(json) = serde_json::to_string(&record)
        && let Err(e) = platform::secure_storage::set_secret_async(
            &pending_invoice_storage_key(purpose, account_key),
            &json,
        )
        .await
    {
        log::warn!("Failed to persist pending Routstr invoice: {e}");
    }
}

pub(crate) async fn clear_pending_routstr_invoice(purpose: &str, account_key: &str) {
    if let Err(e) = platform::secure_storage::delete_secret_async(&pending_invoice_storage_key(
        purpose,
        account_key,
    ))
    .await
    {
        log::warn!("Failed to clear pending Routstr invoice: {e}");
    }
}

#[component]
pub fn RoutstrSettingsPanel(sync: ProviderStateSync, provider_state_ready: bool) -> Element {
    let ProviderStateSync { state, save, .. } = sync;
    let mut api_key_input = use_signal(String::new);
    let mut key_saving = use_signal(|| false);
    let mut key_error = use_signal(|| None::<String>);
    let mut balance = use_signal(|| None::<RoutstrBalance>);
    let balance_loading = use_signal(|| false);
    let mut balance_error = use_signal(|| None::<String>);
    let mut topup_amount = use_signal(|| "1000".to_string());
    let mut topup_invoice = use_signal(|| {
        let account_key = crate::stores::ai_chat_store::current_account_key();
        load_pending_routstr_invoice("topup", &account_key)
    });
    let mut topup_poll_paused = use_signal(|| false);
    let mut topup_checking = use_signal(|| false);
    let mut topup_loading = use_signal(|| false);
    let mut topup_error = use_signal(|| None::<String>);
    let mut cashu_token_input = use_signal(String::new);
    let mut cashu_loading = use_signal(|| false);
    let mut cashu_error = use_signal(|| None::<String>);
    let mut cashu_success = use_signal(|| None::<String>);
    let mut refund_result = use_signal(|| {
        let account_key = crate::stores::ai_chat_store::current_account_key();
        load_pending_routstr_refund(&account_key)
    });
    let mut refund_copied = use_signal(|| false);
    let mut refund_loading = use_signal(|| false);
    let mut refund_error = use_signal(|| None::<String>);
    let mut last_loaded_key = use_signal(|| None::<String>);
    let request_generation = use_stale_guard();

    let current_api_key = state.read().routstr_api_key.clone();

    // Reload account-scoped persisted refund/invoice when the active Nostr account changes.
    let mut last_account_key = use_signal(crate::stores::ai_chat_store::current_account_key);
    use_effect(move || {
        let account_key = crate::stores::ai_chat_store::current_account_key();
        if *last_account_key.peek() != account_key {
            last_account_key.set(account_key.clone());
            topup_invoice.set(load_pending_routstr_invoice("topup", &account_key));
            topup_poll_paused.set(false);
            refund_result.set(load_pending_routstr_refund(&account_key));
            refund_copied.set(false);
        }
    });

    // Balance loader: re-fetch when api_key changes
    use_effect(move || {
        if !provider_state_ready {
            return;
        }
        let key = state.read().routstr_api_key.clone();
        if last_loaded_key.read().as_ref() == key.as_ref() {
            return;
        }
        last_loaded_key.set(key.clone());
        balance.set(None);
        balance_error.set(None);
        let generation = request_generation.bump();

        let Some(key) = key else {
            return;
        };
        load_routstr_balance(
            balance,
            balance_loading,
            balance_error,
            key,
            Some((request_generation, generation)),
        );
    });

    // Invoice payment polling loop (auto-cancels on unmount; checks immediately on restore)
    {
        use_future(move || async move {
            let mut attempts = 0u32;
            let mut last_invoice_id: Option<String> = None;
            loop {
                let invoice = topup_invoice.read().clone();
                let paused = *topup_poll_paused.read();
                let Some(invoice) = invoice else {
                    attempts = 0;
                    last_invoice_id = None;
                    crate::platform::timer::sleep_ms(5000).await;
                    continue;
                };
                if paused {
                    crate::platform::timer::sleep_ms(2000).await;
                    continue;
                }
                let is_fresh_invoice = last_invoice_id.as_deref() != Some(invoice.invoice_id.as_str());
                if is_fresh_invoice {
                    last_invoice_id = Some(invoice.invoice_id.clone());
                    attempts = 0;
                } else {
                    crate::platform::timer::sleep_ms(5000).await;
                }
                // Re-check after sleep in case the invoice was cancelled or replaced.
                if topup_invoice.peek().as_ref().map(|inv| inv.invoice_id.as_str())
                    != Some(invoice.invoice_id.as_str())
                    || *topup_poll_paused.peek()
                {
                    continue;
                }
                attempts += 1;
                if attempts > 60 {
                    topup_error.set(Some(
                        "Automatic payment polling paused. Click \"Check Payment Status\" if you already paid."
                            .to_string(),
                    ));
                    topup_poll_paused.set(true);
                    attempts = 0;
                    continue;
                }
                let account_key = crate::stores::ai_chat_store::current_account_key();
                if let Ok(status) = routstr::get_lightning_invoice_status(&invoice.invoice_id).await {
                    if status.status.as_deref() == Some("paid") {
                        clear_pending_routstr_invoice("topup", &account_key).await;
                        topup_invoice.set(None);
                        topup_poll_paused.set(false);
                        topup_error.set(None);
                        attempts = 0;
                        last_invoice_id = None;
                        let api_key = state.read().routstr_api_key.clone();
                        if let Some(key) = api_key.as_deref()
                            && let Ok(result) = routstr::get_balance(key).await
                        {
                            balance.set(Some(result));
                        }
                    } else if status.status.as_deref() == Some("expired") {
                        clear_pending_routstr_invoice("topup", &account_key).await;
                        topup_error
                            .set(Some("Invoice expired. Please create a new invoice.".to_string()));
                        topup_invoice.set(None);
                        topup_poll_paused.set(false);
                        attempts = 0;
                        last_invoice_id = None;
                    }
                }
            }
        });
    }

    let active_key = current_api_key.clone();
    let active_balance = balance.read().clone();
    let display_balance_sats = active_balance
        .as_ref()
        .and_then(|b| b.balance_msats.map(|m| m / 1000))
        .unwrap_or(0);
    let display_total_spent_sats = active_balance
        .as_ref()
        .and_then(|b| b.total_spent_msats.map(|m| m / 1000))
        .unwrap_or(0);
    let display_total_requests = active_balance
        .as_ref()
        .and_then(|b| b.total_requests)
        .unwrap_or(0);

    let topup_invoice_display = topup_invoice.read().clone();
    let refund_display = refund_result.read().clone();

    rsx! {
        div { class: "rounded-xl border border-border bg-card p-6 space-y-6",
            div {
                h3 { class: "text-lg font-semibold text-foreground", "Routstr" }
                p { class: "mt-1 text-sm text-muted-foreground",
                    "Decentralized AI inference marketplace powered by Bitcoin. Pay per request with Lightning or Cashu."
                }
            }

            if let Some(result) = refund_display.as_ref() {
                if let Some(token) = result.token.as_ref() {
                    div { class: "rounded-lg border border-amber-500/30 bg-amber-500/10 p-4 space-y-2",
                        p { class: "text-sm font-semibold text-foreground",
                            "Unclaimed Routstr Cashu Refund Token"
                        }
                        p { class: "text-xs text-muted-foreground",
                            "Saved securely on this device until you dismiss it. Copy and claim it in any Cashu wallet before dismissing."
                        }
                        p { class: "break-all rounded border border-border bg-background p-2 font-mono text-xs text-foreground", "{token}" }
                        div { class: "flex flex-wrap items-center gap-2",
                            button {
                                r#type: "button",
                                class: "rounded-lg border border-border bg-background px-3 py-1.5 text-xs font-medium transition hover:bg-accent",
                                onclick: move |_| {
                                    let token = refund_result
                                        .read()
                                        .as_ref()
                                        .and_then(|r| r.token.clone())
                                        .unwrap_or_default();
                                    spawn(async move {
                                        if platform::clipboard::copy_to_clipboard(&token).await.is_ok() {
                                            refund_copied.set(true);
                                        }
                                    });
                                },
                                if *refund_copied.read() { "Copied!" } else { "Copy Token" }
                            }
                            button {
                                r#type: "button",
                                class: "rounded-lg border border-red-500/30 px-3 py-1.5 text-xs text-red-600 transition hover:bg-red-500/10 dark:text-red-400",
                                onclick: move |_| {
                                    let account_key = crate::stores::ai_chat_store::current_account_key();
                                    refund_result.set(None);
                                    refund_copied.set(false);
                                    spawn(async move {
                                        clear_pending_routstr_refund(&account_key).await;
                                    });
                                },
                                "Dismiss (I've Saved It)"
                            }
                            if let Some(sats) = result.sats.or_else(|| result.msats.map(|m| m / 1000)) {
                                span { class: "text-xs font-medium text-muted-foreground", "{sats} sats" }
                            }
                        }
                    }
                }
            }

            if active_key.is_none() {
                // API Key entry section
                div { class: "space-y-3",
                    label { class: "text-sm font-medium text-foreground", "API Key or Cashu Token" }
                    input {
                        r#type: "text",
                        class: "w-full rounded-lg border border-border bg-background px-3 py-2 text-sm text-foreground placeholder:text-muted-foreground focus:outline-none focus:ring-2 focus:ring-primary",
                        placeholder: "sk-... or cashuA...",
                        value: "{api_key_input}",
                        oninput: move |e| {
                            api_key_input.set(e.value());
                            key_error.set(None);
                        },
                    }
                    if let Some(err) = key_error.read().as_ref() {
                        p { class: "text-xs text-red-600 dark:text-red-400", "{err}" }
                    }
                    button {
                        r#type: "button",
                        class: "rounded-lg bg-primary px-4 py-2 text-sm font-medium text-primary-foreground transition hover:bg-primary/90 disabled:opacity-60",
                        disabled: *key_saving.read() || api_key_input.read().trim().is_empty(),
                        onclick: move |_| {
                            let input = api_key_input.read().trim().to_string();
                            if input.is_empty() {
                                key_error.set(Some("Please enter an API key or Cashu token".to_string()));
                                return;
                            }
                            key_saving.set(true);
                            key_error.set(None);
                            let input_clone = input.clone();
                            spawn(async move {
                                let final_key = if input_clone.starts_with("cashu") {
                                    match routstr::create_key_from_cashu(&input_clone).await {
                                        Ok(key) => key,
                                        Err(err) => {
                                            key_error.set(Some(err));
                                            key_saving.set(false);
                                            return;
                                        }
                                    }
                                } else {
                                    input_clone
                                };
                                let mut next_state = state.read().clone();
                                next_state.routstr_api_key = Some(final_key);
                                save.call((next_state, None));
                                api_key_input.set(String::new());
                                key_saving.set(false);
                            });
                        },
                        if *key_saving.read() { "Saving..." } else { "Save Key" }
                    }
                    a {
                        href: "https://api.routstr.com",
                        target: "_blank",
                        rel: "noopener noreferrer",
                        class: "block text-xs text-primary hover:underline",
                        "Create a key at routstr.com →"
                    }
                }
            } else {
                // Balance + Topup + Refund section
                div { class: "space-y-4",
                    // Balance card
                    div { class: "rounded-lg border border-border p-4",
                        div { class: "flex items-center justify-between",
                            div {
                                p { class: "text-sm text-muted-foreground", "Balance" }
                                p { class: "text-2xl font-bold text-foreground",
                                    "{display_balance_sats}"
                                    span { class: "ml-1 text-sm font-normal text-muted-foreground", "sats" }
                                }
                            }
                            button {
                                r#type: "button",
                                class: "rounded-lg border border-border px-3 py-1.5 text-xs transition hover:bg-accent disabled:opacity-60",
                                disabled: *balance_loading.read(),
                                onclick: move |_| {
                                    let key = state.read().routstr_api_key.clone().unwrap_or_default();
                                    load_routstr_balance(
                                        balance,
                                        balance_loading,
                                        balance_error,
                                        key,
                                        None,
                                    );
                                },
                                if *balance_loading.read() { "Loading..." } else { "Refresh" }
                            }
                        }
                        if display_total_requests > 0 || display_total_spent_sats > 0 {
                            div { class: "mt-2 flex gap-4 text-xs text-muted-foreground",
                                span { "{display_total_requests} requests" }
                                span { "{display_total_spent_sats} sats spent" }
                            }
                        }
                        if let Some(err) = balance_error.read().as_ref() {
                            p { class: "mt-2 text-xs text-red-600 dark:text-red-400", "{err}" }
                        }
                    }

                    // Top up via Lightning
                    div { class: "rounded-lg border border-border p-4 space-y-3",
                        p { class: "text-sm font-medium text-foreground", "Top Up via Lightning" }
                        div { class: "flex gap-2",
                            input {
                                r#type: "number",
                                class: "w-32 rounded-lg border border-border bg-background px-3 py-2 text-sm text-foreground focus:outline-none focus:ring-2 focus:ring-primary",
                                placeholder: "sats",
                                value: "{topup_amount}",
                                oninput: move |e| { topup_amount.set(e.value()); },
                            }
                            button {
                                r#type: "button",
                                class: "rounded-lg bg-primary px-4 py-2 text-sm font-medium text-primary-foreground transition hover:bg-primary/90 disabled:opacity-60",
                                disabled: *topup_loading.read(),
                                onclick: move |_| {
                                    let amount = match topup_amount.read().trim().parse::<u64>() {
                                        Ok(a) if a > 0 => a,
                                        _ => {
                                            topup_error.set(Some("Enter a valid amount in sats".to_string()));
                                            return;
                                        }
                                    };
                                    let api_key = state.read().routstr_api_key.clone().unwrap_or_default();
                                    let account_key = crate::stores::ai_chat_store::current_account_key();
                                    topup_error.set(None);
                                    topup_loading.set(true);
                                    spawn(async move {
                                        match routstr::create_lightning_invoice(amount, "topup", Some(&api_key)).await {
                                            Ok(invoice) => {
                                                save_pending_routstr_invoice("topup", &account_key, &invoice).await;
                                                topup_poll_paused.set(false);
                                                topup_invoice.set(Some(invoice));
                                            }
                                            Err(err) => {
                                                topup_error.set(Some(err));
                                            }
                                        }
                                        topup_loading.set(false);
                                    });
                                },
                                if *topup_loading.read() { "Creating..." } else { "Create Invoice" }
                            }
                        }
                        if let Some(err) = topup_error.read().as_ref() {
                            p { class: "text-xs text-red-600 dark:text-red-400", "{err}" }
                        }
                        if let Some(invoice) = topup_invoice_display.as_ref() {
                            if let Some(bolt11) = invoice.bolt11.as_deref() {
                                LightningInvoicePanel {
                                    invoice: bolt11.trim().to_uppercase(),
                                }
                                p { class: "text-xs text-muted-foreground", "Pay the invoice to add funds" }
                            }
                            div { class: "flex flex-wrap gap-2",
                                button {
                                    r#type: "button",
                                    class: "rounded-lg border border-border px-3 py-1.5 text-xs transition hover:bg-accent disabled:opacity-60",
                                    disabled: *topup_checking.read(),
                                    onclick: move |_| {
                                        let Some(inv) = topup_invoice.read().clone() else {
                                            return;
                                        };
                                        let account_key = crate::stores::ai_chat_store::current_account_key();
                                        topup_checking.set(true);
                                        topup_error.set(None);
                                        spawn(async move {
                                            match routstr::get_lightning_invoice_status(&inv.invoice_id).await {
                                                Ok(status) => {
                                                    if status.status.as_deref() == Some("paid") {
                                                        clear_pending_routstr_invoice("topup", &account_key).await;
                                                        topup_invoice.set(None);
                                                        topup_poll_paused.set(false);
                                                        if let Some(key) = state.read().routstr_api_key.clone().as_deref()
                                                            && let Ok(result) = routstr::get_balance(key).await
                                                        {
                                                            balance.set(Some(result));
                                                        }
                                                    } else if status.status.as_deref() == Some("expired") {
                                                        clear_pending_routstr_invoice("topup", &account_key).await;
                                                        topup_invoice.set(None);
                                                        topup_poll_paused.set(false);
                                                        topup_error.set(Some("Invoice expired. Please create a new invoice.".to_string()));
                                                    } else {
                                                        topup_poll_paused.set(false);
                                                        topup_error.set(Some("Invoice is still pending payment.".to_string()));
                                                    }
                                                }
                                                Err(err) => {
                                                    topup_error.set(Some(err));
                                                }
                                            }
                                            topup_checking.set(false);
                                        });
                                    },
                                    if *topup_checking.read() { "Checking..." } else { "Check Payment Status" }
                                }
                                button {
                                    r#type: "button",
                                    class: "rounded-lg border border-border px-3 py-1.5 text-xs text-muted-foreground transition hover:bg-accent",
                                    onclick: move |_| {
                                        let account_key = crate::stores::ai_chat_store::current_account_key();
                                        topup_invoice.set(None);
                                        topup_poll_paused.set(false);
                                        topup_error.set(None);
                                        spawn(async move {
                                            clear_pending_routstr_invoice("topup", &account_key).await;
                                        });
                                    },
                                    "Cancel Invoice"
                                }
                            }
                        }
                    }

                    // Top up via Cashu
                    div { class: "rounded-lg border border-border p-4 space-y-3",
                        p { class: "text-sm font-medium text-foreground", "Top Up via Cashu Token" }
                        textarea {
                            class: "w-full rounded-lg border border-border bg-background px-3 py-2 text-sm text-foreground placeholder:text-muted-foreground focus:outline-none focus:ring-2 focus:ring-primary resize-y",
                            rows: "2",
                            placeholder: "cashuA...",
                            value: "{cashu_token_input}",
                            oninput: move |e| {
                                cashu_token_input.set(e.value());
                                cashu_error.set(None);
                                cashu_success.set(None);
                            },
                        }
                        if let Some(err) = cashu_error.read().as_ref() {
                            p { class: "text-xs text-red-600 dark:text-red-400", "{err}" }
                        }
                        if let Some(msg) = cashu_success.read().as_ref() {
                            p { class: "text-xs text-green-600 dark:text-green-400", "{msg}" }
                        }
                        button {
                            r#type: "button",
                            class: "rounded-lg bg-primary px-4 py-2 text-sm font-medium text-primary-foreground transition hover:bg-primary/90 disabled:opacity-60",
                            disabled: *cashu_loading.read() || cashu_token_input.read().trim().is_empty(),
                            onclick: move |_| {
                                let token = cashu_token_input.read().trim().to_string();
                                if token.is_empty() {
                                    return;
                                }
                                let api_key = state.read().routstr_api_key.clone().unwrap_or_default();
                                cashu_loading.set(true);
                                spawn(async move {
                                    match routstr::topup_with_cashu(&api_key, &token).await {
                                        Ok(result) => {
                                            let sats = result.msats.map(|m| m / 1000).unwrap_or(0);
                                            cashu_success.set(Some(format!("Added {} sats", sats)));
                                            cashu_error.set(None);
                                            cashu_token_input.set(String::new());
                                            // Refresh balance
                                            let key = state.read().routstr_api_key.clone().unwrap_or_default();
                                            load_routstr_balance(
                                                balance,
                                                balance_loading,
                                                balance_error,
                                                key,
                                                None,
                                            );
                                        }
                                        Err(err) => {
                                            cashu_error.set(Some(err));
                                        }
                                    }
                                    cashu_loading.set(false);
                                });
                            },
                            if *cashu_loading.read() { "Processing..." } else { "Top Up" }
                        }
                    }

                    // Refund / Withdraw
                    div { class: "rounded-lg border border-border p-4 space-y-3",
                        p { class: "text-sm font-medium text-foreground", "Withdraw" }
                        p { class: "text-xs text-muted-foreground",
                            "Withdraw your remaining balance as a Cashu token. The token can be claimed in any Cashu wallet."
                        }
                        button {
                            r#type: "button",
                            class: "rounded-lg border border-red-500/20 px-4 py-2 text-sm text-red-600 transition hover:bg-red-500/10 dark:text-red-400 disabled:opacity-60",
                            disabled: *refund_loading.read(),
                            onclick: move |_| {
                                let api_key = state.read().routstr_api_key.clone().unwrap_or_default();
                                let account_key = crate::stores::ai_chat_store::current_account_key();
                                refund_loading.set(true);
                                spawn(async move {
                                    match routstr::refund(&api_key).await {
                                        Ok(result) => {
                                            if result.token.as_ref().is_some_and(|t| !t.trim().is_empty()) {
                                                save_pending_routstr_refund(&account_key, &result).await;
                                            }
                                            refund_copied.set(false);
                                            refund_result.set(Some(result));
                                            refund_error.set(None);
                                            // Refresh balance
                                            let key = state.read().routstr_api_key.clone().unwrap_or_default();
                                            load_routstr_balance(
                                                balance,
                                                balance_loading,
                                                balance_error,
                                                key,
                                                None,
                                            );
                                        }
                                        Err(err) => {
                                            refund_error.set(Some(err));
                                        }
                                    }
                                    refund_loading.set(false);
                                });
                            },
                            if *refund_loading.read() { "Processing..." } else { "Withdraw Remaining Balance" }
                        }
                        if let Some(err) = refund_error.read().as_ref() {
                            p { class: "text-xs text-red-600 dark:text-red-400", "{err}" }
                        }
                    }

                    // Replace key
                    div { class: "pt-2",
                        button {
                            r#type: "button",
                            class: "text-xs text-muted-foreground hover:text-foreground transition",
                            onclick: move |_| {
                                let mut next_state = state.read().clone();
                                next_state.routstr_api_key = None;
                                save.call((next_state, None));
                                balance.set(None);
                                balance_error.set(None);
                                topup_invoice.set(None);
                                topup_poll_paused.set(false);
                                topup_error.set(None);
                                cashu_success.set(None);
                                cashu_error.set(None);
                                // Keep any unclaimed `refund_result` persisted and visible until
                                // the user explicitly dismisses it after saving the Cashu token.
                                let account_key = crate::stores::ai_chat_store::current_account_key();
                                spawn(async move {
                                    clear_pending_routstr_invoice("topup", &account_key).await;
                                });
                            },
                            "Replace Key"
                        }
                    }
                }
            }
        }
    }
}

fn load_routstr_balance(
    mut balance: Signal<Option<RoutstrBalance>>,
    mut balance_loading: Signal<bool>,
    mut balance_error: Signal<Option<String>>,
    api_key: String,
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
        match routstr::get_balance(&api_key).await {
            Ok(result) => {
                if current() {
                    balance.set(Some(result));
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

