use crate::stores::cashu;
use crate::platform::clipboard::copy_to_clipboard;
use crate::platform::spawn::spawn_forever_catch_unwind;
use crate::utils::{format::truncate_pubkey, shorten_url};
use dioxus::prelude::*;
use dioxus::core::use_drop;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::components::cashu::unit_input::{CashuUnitAmountInput, CashuUnitPills};
use crate::components::icons::{AlertTriangleIcon, CheckCircleIcon};
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::Modal;
use nostrblue_protocol::cashu_types::{
    format_cashu_amount, format_cashu_amount_short, normalize_cashu_unit, parse_cashu_amount_input,
};
#[component]
pub fn CashuSendModal(on_close: EventHandler<()>) -> Element {
    let open = use_signal(|| true);
    let mut amount = use_signal(String::new);
    let mints = use_memo(cashu::get_mints);
    let mut selected_mint = use_signal(|| mints.read().first().cloned().unwrap_or_default());
    let mut selected_unit = use_signal(|| "sat".to_string());
    let mut is_sending = use_signal(|| false);
    let mut error_message = use_signal(|| Option::<String>::None);
    let mut token_result = use_signal(|| Option::<String>::None);
    let mut p2pk_enabled = use_signal(|| false);
    let mut p2bk_enabled = use_signal(|| false);
    let mut recipient_pubkey = use_signal(String::new);
    let mut lock_duration = use_signal(|| 1u64);
    let mut estimated_fee = use_signal(|| Option::<u64>::None);
    let mut is_estimating_fee = use_signal(|| false);
    let fee_request_id = use_stale_guard();
    let mut token_claimed = use_signal(|| Option::<bool>::None);
    let watcher_request_id = use_stale_guard();
    let is_mounted = use_hook(|| Rc::new(Cell::new(true)));
    let toast = consume_toast();
    let is_mounted_cleanup = is_mounted.clone();
    use_drop(move || {
        is_mounted_cleanup.set(false);
    });
    use_effect(move || {
        let current_mints = mints.read().clone(); // Reactive - reads from memo
        let current_selection = selected_mint.read().clone();
        if current_selection.is_empty() {
            if let Some(first_mint) = current_mints.first() {
                selected_mint.set(first_mint.clone());
            }
        } else if !current_mints.contains(&current_selection) {
            if let Some(first_mint) = current_mints.first() {
                selected_mint.set(first_mint.clone());
            } else {
                selected_mint.set(String::new());
            }
        }
    });
    let mint_unit_balances = use_memo(move || {
        let mint = selected_mint.read().clone();
        if mint.is_empty() {
            Vec::new()
        } else {
            cashu::get_mint_balances_by_unit(&mint)
        }
    });
    let available_units = use_memo(move || {
        let funded: Vec<String> = mint_unit_balances
            .read()
            .iter()
            .map(|(u, _)| u.clone())
            .collect();
        if !funded.is_empty() {
            funded
        } else {
            let mint = selected_mint.read().clone();
            if mint.is_empty() {
                vec!["sat".to_string()]
            } else {
                cashu::get_mint_available_units(&mint)
            }
        }
    });
    let selected_unit_balance = use_memo(move || {
        let mint = selected_mint.read().clone();
        let unit = selected_unit.read().clone();
        if mint.is_empty() {
            0
        } else {
            cashu::get_mint_unit_spendable_balance(&mint, &unit)
        }
    });
    use_effect(move || {
        let units = available_units.read().clone();
        let current = normalize_cashu_unit(&selected_unit.peek());
        if !units.iter().any(|u| normalize_cashu_unit(u) == current) {
            let next = if units.iter().any(|u| u == "sat") {
                "sat".to_string()
            } else {
                units
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "sat".to_string())
            };
            selected_unit.set(next);
            amount.set(String::new());
            estimated_fee.set(None);
        }
    });
    use_effect(move || {
        let amount_str = amount.read().clone();
        let mint = selected_mint.read().clone();
        let unit = selected_unit.read().clone();
        let amount_minor = match parse_cashu_amount_input(&amount_str, &unit) {
            Ok(a) if a > 0 => a,
            _ => {
                // Invalidate in-flight requests and clear loading state
                fee_request_id.bump();
                is_estimating_fee.set(false);
                estimated_fee.set(None);
                return;
            }
        };
        if mint.is_empty() {
            // Invalidate in-flight requests and clear loading state
            fee_request_id.bump();
            is_estimating_fee.set(false);
            estimated_fee.set(None);
            return;
        }
        let current_id = fee_request_id.bump();
        is_estimating_fee.set(true);
        spawn(async move {
            match cashu::estimate_send_fee_unit(mint, &unit, amount_minor).await {
                Ok(fee) => {
                    if fee_request_id.current() == current_id {
                        estimated_fee.set(Some(fee));
                        is_estimating_fee.set(false);
                    }
                }
                Err(e) => {
                    if fee_request_id.current() == current_id {
                        log::debug!("Fee estimation failed: {}", e);
                        estimated_fee.set(None);
                        is_estimating_fee.set(false);
                    }
                }
            }
        });
    });
    let on_send = {
        let is_mounted = is_mounted.clone();
        move |_| {
            if *is_sending.read() {
                return;
            }
            let amount_str = amount.read().clone();
            let mint = selected_mint.read().clone();
            let unit = selected_unit.read().clone();
            let is_p2pk = *p2pk_enabled.read();
            let is_p2bk = *p2bk_enabled.read();
            let recipient = recipient_pubkey.read().clone();
            let lock_days = *lock_duration.read();
            let is_mounted_for_watch = is_mounted.clone();
            let amount_minor = match parse_cashu_amount_input(&amount_str, &unit) {
                Ok(a) if a > 0 => a,
                Ok(_) => {
                    error_message.set(Some("Please enter a valid amount".to_string()));
                    return;
                }
                Err(err) => {
                    error_message.set(Some(err));
                    return;
                }
            };
            if mint.is_empty() {
                error_message.set(Some("Please select a mint".to_string()));
                return;
            }
            if is_p2pk {
                if recipient.trim().is_empty() {
                    error_message.set(Some(
                        "Please enter a recipient npub or public key".to_string(),
                    ));
                    return;
                }
                if cashu::parse_cashu_p2pk_pubkey(&recipient).is_err() {
                    error_message.set(Some(
                        "Invalid pubkey format. Use npub1..., 64-char hex, or 66-char P2PK key (02.../03...)".to_string(),
                    ));
                    return;
                }
            }
            is_sending.set(true);
            error_message.set(None);
            token_result.set(None);
            let session_gen = crate::stores::auth_store::session_generation();
            let toast_api = toast;
            spawn_forever_catch_unwind("cashu_send_tokens", async move {
                let mint_for_watch = mint.clone();
                let result = if is_p2pk {
                    let days = if lock_days == 0 { None } else { Some(lock_days) };
                    cashu::send_tokens_p2pk_unit(
                        mint,
                        &unit,
                        amount_minor,
                        recipient,
                        days,
                        is_p2bk,
                    )
                    .await
                } else {
                    cashu::send_tokens_unit(mint, &unit, amount_minor).await
                };
                if !crate::stores::auth_store::session_current(session_gen) {
                    return;
                }
                match result {
                    Ok(token_string) => {
                        let mounted = token_result
                            .try_write()
                            .map(|mut w| *w = Some(token_string.clone()))
                            .is_ok();
                        if let Ok(mut w) = is_sending.try_write() {
                            *w = false;
                        }
                        if let Ok(mut w) = amount.try_write() {
                            *w = String::new();
                        }
                        if let Ok(mut w) = recipient_pubkey.try_write() {
                            *w = String::new();
                        }
                        if !mounted {
                            toast_api.info(
                                format!(
                                    "Created {} Cashu token — check Wallet Health to reclaim if unshared.",
                                    format_cashu_amount(amount_minor, &unit)
                                ),
                                ToastOptions::new().duration(Duration::from_secs(6)),
                            );
                            return;
                        }

                        // Only show "Pending" when claim tracking is active
                        match cashu::extract_y_values_from_token(&token_string) {
                            Ok(y_values) if !y_values.is_empty() => {
                                // Invalidate any previous watcher and start new one
                                let current_watcher_id = watcher_request_id.bump();
                                if let Ok(mut w) = token_claimed.try_write() {
                                    *w = Some(false);
                                }
                                cashu::watch_sent_token_claims(
                                    mint_for_watch,
                                    y_values,
                                    move || {
                                        // Only update if this watcher is still the active one
                                        if is_mounted_for_watch.get()
                                            && watcher_request_id.current() == current_watcher_id
                                            && let Ok(mut w) = token_claimed.try_write()
                                        {
                                            *w = Some(true);
                                        }
                                    },
                                );
                            }
                            _ => {
                                // No tracking available - don't show status badge
                                // Also invalidate any pending watchers
                                watcher_request_id.bump();
                                if let Ok(mut w) = token_claimed.try_write() {
                                    *w = None;
                                }
                            }
                        }
                    }
                    Err(e) => {
                        let msg = format!("Failed to send: {}", e);
                        let mounted = error_message
                            .try_write()
                            .map(|mut w| *w = Some(msg.clone()))
                            .is_ok();
                        if let Ok(mut w) = is_sending.try_write() {
                            *w = false;
                        }
                        if !mounted {
                            toast_api.error(
                                msg,
                                ToastOptions::new().duration(Duration::from_secs(5)),
                            );
                        }
                    }
                }
            });
        }
    };
    rsx! {
        Modal {
            open: open,
            size: ModalSize::Md,
            on_close: move |_| {
                on_close.call(());
            },
            div { class: "px-6 py-4 border-b border-border flex items-center justify-between",
                DialogTitle { class: "text-xl font-bold", "Send Tokens" }
                button {
                    class: "text-2xl text-muted-foreground hover:text-foreground transition",
                    onclick: move |_| on_close.call(()),
                    "×"
                }
            }
            div { class: "p-6 space-y-4",
                if !mints.read().is_empty() {
                    div {
                        label { class: "block text-sm font-semibold mb-2", "Select Mint" }
                        select {
                            class: "w-full px-4 py-3 bg-background border border-border rounded-lg",
                            value: selected_mint.read().clone(),
                            onchange: move |evt| selected_mint.set(evt.value()),
                            for mint_url in mints.read().iter() {
                                {
                                    let bal_summary = format_mint_unit_balances_inline(mint_url);
                                    rsx! {
                                        option { value: mint_url.clone(),
                                            "{shorten_url(mint_url, 32)} ({bal_summary})"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                CashuUnitPills {
                    units: available_units.read().clone(),
                    selected: selected_unit,
                    balances: mint_unit_balances.read().clone(),
                    label: Some("Currency Unit".to_string()),
                    disabled: *is_sending.read(),
                    on_change: move |_| {
                        amount.set(String::new());
                        estimated_fee.set(None);
                    },
                }
                div { class: "space-y-1",
                    CashuUnitAmountInput {
                        unit: selected_unit,
                        amount: amount,
                        available_balance: Some(*selected_unit_balance.read()),
                        disabled: *is_sending.read(),
                    }
                    p { class: "text-xs text-muted-foreground font-mono tabular-nums",
                        "Available: {format_cashu_amount(*selected_unit_balance.read(), &selected_unit.read())}"
                    }
                }
                div { class: "flex items-center justify-between py-2",
                    div {
                        label { class: "text-sm font-semibold", "Lock to recipient (P2PK)" }
                        p { class: "text-xs text-muted-foreground",
                            "Only the specified npub can redeem this token"
                        }
                    }
                    button {
                        r#type: "button",
                        class: if *p2pk_enabled.read() { "w-12 h-6 rounded-full bg-blue-500 relative transition-colors cursor-pointer" } else { "w-12 h-6 rounded-full bg-muted border border-border relative transition-colors cursor-pointer" },
                        onclick: move |_| {
                            let current = *p2pk_enabled.read();
                            p2pk_enabled.set(!current);
                            if current {
                                recipient_pubkey.set(String::new());
                                p2bk_enabled.set(false);
                            }
                        },
                        div { class: if *p2pk_enabled.read() { "w-5 h-5 rounded-full bg-white absolute top-0.5 right-0.5 transition-all" } else { "w-5 h-5 rounded-full bg-white absolute top-0.5 left-0.5 transition-all" } }
                    }
                }
                if *p2pk_enabled.read() {
                    div { class: "flex items-center justify-between py-2 border-t border-border mt-2 pt-3",
                        div {
                            label { class: "text-sm font-semibold", "Enhanced privacy (P2BK)" }
                            p { class: "text-xs text-muted-foreground",
                                "The mint cannot see which nostr account receives this token"
                            }
                        }
                        button {
                            r#type: "button",
                            role: "switch",
                            aria_checked: if *p2bk_enabled.read() { "true" } else { "false" },
                            aria_label: "Toggle P2BK privacy",
                            class: if *p2bk_enabled.read() { "w-12 h-6 rounded-full bg-violet-500 relative transition-colors cursor-pointer" } else { "w-12 h-6 rounded-full bg-muted border border-border relative transition-colors cursor-pointer" },
                            onclick: move |_| {
                                let current = *p2bk_enabled.read();
                                p2bk_enabled.set(!current);
                            },
                            div { class: if *p2bk_enabled.read() { "w-5 h-5 rounded-full bg-white absolute top-0.5 right-0.5 transition-all" } else { "w-5 h-5 rounded-full bg-white absolute top-0.5 left-0.5 transition-all" } }
                        }
                    }
                }
                if *p2pk_enabled.read() {
                    div {
                        label { class: "block text-sm font-semibold mb-2",
                            "Recipient (npub or hex pubkey)"
                        }
                        input {
                            class: "w-full px-4 py-3 bg-background border border-border rounded-lg text-sm font-mono",
                            r#type: "text",
                            placeholder: "npub1..., 64-char hex, or 02.../03... P2PK key",
                            value: recipient_pubkey.read().clone(),
                            oninput: move |evt| recipient_pubkey.set(evt.value()),
                        }
                        p { class: "text-xs text-muted-foreground mt-1",
                            "The token can only be redeemed by this user's wallet"
                        }
                    }
                    div {
                        label { class: "block text-sm font-semibold mb-2", "Lock duration" }
                        div { class: "flex gap-2",
                            button {
                                class: if *lock_duration.read() == 1 { "flex-1 px-3 py-2 text-sm rounded-lg border border-blue-500 bg-blue-500/10 text-blue-500 font-medium" } else { "flex-1 px-3 py-2 text-sm rounded-lg border border-border hover:border-blue-500/50 transition" },
                                onclick: move |_| lock_duration.set(1),
                                "1 day"
                            }
                            button {
                                class: if *lock_duration.read() == 7 { "flex-1 px-3 py-2 text-sm rounded-lg border border-blue-500 bg-blue-500/10 text-blue-500 font-medium" } else { "flex-1 px-3 py-2 text-sm rounded-lg border border-border hover:border-blue-500/50 transition" },
                                onclick: move |_| lock_duration.set(7),
                                "1 week"
                            }
                            button {
                                class: if *lock_duration.read() == 0 { "flex-1 px-3 py-2 text-sm rounded-lg border border-blue-500 bg-blue-500/10 text-blue-500 font-medium" } else { "flex-1 px-3 py-2 text-sm rounded-lg border border-border hover:border-blue-500/50 transition" },
                                onclick: move |_| lock_duration.set(0),
                                "Forever"
                            }
                        }
                        p { class: "text-xs text-muted-foreground mt-1",
                            if *lock_duration.read() == 0 {
                                "Token never expires"
                            } else {
                                "Token expires after lock period if unclaimed"
                            }
                        }
                    }
                }
                if let Some(msg) = error_message.read().as_ref() {
                    div { class: "bg-destructive/10 border border-destructive/30 rounded-xl p-4",
                        div { class: "flex items-start gap-3",
                            AlertTriangleIcon { class: "w-5 h-5 text-destructive shrink-0 mt-0.5".to_string() }
                            div {
                                p { class: "text-sm text-destructive",
                                    "{msg}"
                                }
                            }
                        }
                    }
                }
                if let Some(token) = token_result.read().as_ref() {
                    div { class: "bg-emerald-500/10 border border-emerald-500/30 rounded-xl p-4",
                        div { class: "space-y-2",
                            div { class: "flex items-start gap-3",
                                CheckCircleIcon { class: "w-5 h-5 text-emerald-500 shrink-0 mt-0.5".to_string() }
                                div { class: "flex-1",
                                    div { class: "flex items-center justify-between",
                                        p { class: "text-sm font-semibold text-emerald-700 dark:text-emerald-300",
                                            "Token created successfully!"
                                        }
                                        match *token_claimed.read() {
                                            Some(true) => rsx! {
                                                span { class: "px-2 py-0.5 text-xs font-medium bg-violet-500/15 text-violet-600 dark:text-violet-400 rounded-full",
                                                    "Claimed"
                                                }
                                            },
                                            Some(false) => rsx! {
                                                span { class: "px-2 py-0.5 text-xs font-medium bg-amber-500/15 text-amber-700 dark:text-amber-300 rounded-full animate-pulse",
                                                    "Pending"
                                                }
                                            },
                                            None => rsx! {},
                                        }
                                    }
                                }
                            }
                            div {
                                label { class: "block text-xs font-semibold mb-1 text-emerald-700 dark:text-emerald-300",
                                    "Share this token:"
                                }
                                crate::components::animated_qr::AnimatedQr {
                                    token: token.clone(),
                                }
                                div { class: "flex gap-2",
                                    textarea {
                                        id: "send-token",
                                        class: "flex-1 px-3 py-2 bg-background border border-emerald-500/40 rounded-lg font-mono text-xs min-h-[80px] text-foreground",
                                        readonly: true,
                                        value: token.clone(),
onclick: move |_| {
                                            #[cfg(feature = "web")]
                                            crate::platform::dom::select_text("send-token");
                                        },
                                    }
                                    button {
                                        class: "px-3 py-2 bg-green-600 hover:bg-green-700 text-white text-xs rounded transition",
                                        onclick: move |_| {
                                            if let Some(token_to_copy) = token_result.read().clone() {
                                                spawn(async move {
                                                    if let Err(e) = copy_to_clipboard(&token_to_copy).await {
                                                        log::warn!("Failed to copy to clipboard: {:?}", e);
                                                    }
                                                });
                                            }
                                        },
                                        "Copy"
                                    }
                                }
                            }
                        }
                    }
                }
                {
                    let unit_now = selected_unit.read().clone();
                    let parsed_amount = parse_cashu_amount_input(&amount.read(), &unit_now).ok();
                    rsx! {
                        div { class: "bg-accent/50 rounded-lg p-4",
                            h4 { class: "text-sm font-semibold mb-2", "Preview" }
                            div { class: "space-y-2 text-sm",
                                div { class: "flex justify-between",
                                    span { class: "text-muted-foreground", "Amount:" }
                                    span { class: "font-mono tabular-nums",
                                        if let Some(amt) = parsed_amount {
                                            "{format_cashu_amount(amt, &unit_now)}"
                                        } else {
                                            "—"
                                        }
                                    }
                                }
                                div { class: "flex justify-between",
                                    span { class: "text-muted-foreground", "Mint fee:" }
                                    if *is_estimating_fee.read() {
                                        span { class: "text-muted-foreground italic", "calculating..." }
                                    } else if let Some(fee) = *estimated_fee.read() {
                                        if fee > 0 {
                                            span { class: "font-mono text-amber-500 tabular-nums", "{format_cashu_amount(fee, &unit_now)}" }
                                        } else {
                                            span { class: "font-mono text-green-500 tabular-nums", "{format_cashu_amount(0, &unit_now)} (free)" }
                                        }
                                    } else {
                                        span { class: "text-muted-foreground", "—" }
                                    }
                                }
                                if let Some(fee) = *estimated_fee.read() {
                                    if fee > 0 {
                                        if let Some(amt) = parsed_amount {
                                            div { class: "flex justify-between pt-1 border-t border-border/50",
                                                span { class: "text-muted-foreground font-semibold",
                                                    "Total:"
                                                }
                                                if let Some(total) = amt.checked_add(fee) {
                                                    span { class: "font-mono font-semibold tabular-nums",
                                                        "{format_cashu_amount(total, &unit_now)}"
                                                    }
                                                } else {
                                                    span { class: "font-mono font-semibold text-destructive",
                                                        "Amount too large"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                                div { class: "flex justify-between",
                                    span { class: "text-muted-foreground", "Mint:" }
                                    span { class: "font-mono text-xs truncate max-w-[200px]",
                                        "{selected_mint.read()}"
                                    }
                                }
                                div { class: "flex justify-between",
                                    span { class: "text-muted-foreground", "Type:" }
                                    if *p2pk_enabled.read() && *p2bk_enabled.read() {
                                        span { class: "text-purple-500 font-semibold", "P2PK + Privacy (P2BK)" }
                                    } else if *p2pk_enabled.read() {
                                        span { class: "text-blue-500 font-semibold", "P2PK (Locked)" }
                                    } else {
                                        span { "Bearer token" }
                                    }
                                }
                                if *p2pk_enabled.read() && !recipient_pubkey.read().is_empty() {
                                    div { class: "flex justify-between",
                                        span { class: "text-muted-foreground", "Recipient:" }
                                        span { class: "font-mono text-xs truncate max-w-[180px]",
                                            {truncate_pubkey(&recipient_pubkey.read())}
                                        }
                                    }
                                    div { class: "flex justify-between",
                                        span { class: "text-muted-foreground", "Lock:" }
                                        span {
                                            if *lock_duration.read() == 0 {
                                                "Forever"
                                            } else {
                                                "{lock_duration} day(s)"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            div { class: "px-6 py-4 border-t border-border flex gap-3",
                button {
                    class: "flex-1 px-4 py-3 bg-accent hover:bg-accent/80 rounded-lg transition",
                    onclick: move |_| on_close.call(()),
                    "Cancel"
                }
                {
                    let is_disabled = *is_sending.read()
                        || parse_cashu_amount_input(&amount.read(), &selected_unit.read()).is_err()
                        || selected_mint.read().is_empty()  // Mirrors on_send validation
                        || (*p2pk_enabled.read() && recipient_pubkey.read().is_empty());
                    rsx! {
                        button {
                            class: if is_disabled { "flex-1 px-4 py-3 bg-blue-500 text-white font-semibold rounded-lg transition opacity-50 cursor-not-allowed" } else { "flex-1 px-4 py-3 bg-blue-500 hover:bg-blue-600 text-white font-semibold rounded-lg transition" },
                            disabled: is_disabled,
                            onclick: on_send,
                            if *is_sending.read() {
                                "Sending..."
                            } else if *p2pk_enabled.read() && *p2bk_enabled.read() {
                                "Send Private Token"
                            } else if *p2pk_enabled.read() {
                                "Send P2PK Token"
                            } else {
                                "Send Tokens"
                            }
                        }
                    }
                }
            }
        }
    }
}

fn format_mint_unit_balances_inline(mint_url: &str) -> String {
    let balances = cashu::get_mint_balances_by_unit(mint_url);
    if balances.is_empty() {
        return "0 sats".to_string();
    }
    balances
        .iter()
        .map(|(u, amt)| format_cashu_amount_short(*amt, u))
        .collect::<Vec<_>>()
        .join(" · ")
}
