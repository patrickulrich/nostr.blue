use crate::components::icons::{CameraIcon, XIcon};
use crate::platform::spawn::spawn_forever_catch_unwind;
use crate::stores::cashu;
use crate::stores::cashu::{ReceiveTokensOptions, TokenPreview};
use crate::stores::ui::online_status::ONLINE_STATUS;
use dioxus::prelude::*;
use dioxus::core::Task;
use nostrblue_protocol::cashu_types::format_cashu_amount;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::time::Duration;
use crate::components::modal::DialogTitle;
use crate::components::Modal;
use crate::components::modal::ModalSize;
fn is_ur_fragment(raw: &str) -> bool {
    raw.trim()
        .get(..3)
        .is_some_and(|p| p.eq_ignore_ascii_case("ur:"))
}

#[component]
pub fn CashuReceiveModal(
    on_close: EventHandler<()>,
    #[props(default)] initial_token: Option<String>,
) -> Element {
    let open = use_signal(|| true);
    let initial_trimmed = initial_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let initial_is_ur = initial_trimmed.as_deref().is_some_and(is_ur_fragment);
    let initial_prefill_token = if initial_is_ur {
        String::new()
    } else {
        initial_trimmed
            .as_deref()
            .map(|s| nostrblue_protocol::cashu_types::strip_cashu_uri_prefix(s).to_string())
            .unwrap_or_default()
    };
    let mut token_string = use_signal(|| initial_prefill_token.clone());
    let mut is_receiving = use_signal(|| false);
    let mut is_previewing = use_signal(|| false);
    let mut error_message = use_signal(|| Option::<String>::None);
    let mut success_message = use_signal(|| Option::<String>::None);
    let mut preview = use_signal(|| Option::<TokenPreview>::None);
    let mut trust_prompt_mint = use_signal(|| Option::<String>::None);
    let mut preview_task = use_signal(|| None::<Task>);
    let mut show_trust_prompt = use_signal(|| false);
    let mut show_scanner = use_signal(|| initial_is_ur);
    let toast = consume_toast();

    // Auto-preview a prefilled token (from QR / `/wallet` ClaimToken) on mount so
    // the user sees mint/amount and unknown-mint status before clicking Receive (`P2-23`).
    use_effect(move || {
        let initial = initial_prefill_token.clone();
        if initial.starts_with("cashuA") || initial.starts_with("cashuB") {
            is_previewing.set(true);
            let snapshot = initial.clone();
            let new_task = spawn(async move {
                match cashu::preview_token(snapshot.clone()).await {
                    Ok(p) => {
                        if token_string.peek().trim() == snapshot {
                            preview.set(Some(p));
                            error_message.set(None);
                            is_previewing.set(false);
                        }
                    }
                    Err(e) => {
                        if token_string.peek().trim() == snapshot {
                            preview.set(None);
                            error_message.set(Some(e));
                            is_previewing.set(false);
                        }
                    }
                }
            });
            preview_task.set(Some(new_task));
        }
    });
    let on_token_change = move |evt: FormEvent| {
        let value = evt.value();
        token_string.set(value.clone());
        preview.set(None);
        trust_prompt_mint.set(None);
        error_message.set(None);
        show_trust_prompt.set(false);
        if let Some(task) = preview_task.read().as_ref() {
            task.cancel();
            is_previewing.set(false);
        }
        preview_task.set(None);
        let trimmed = value.trim().to_string();
        let stripped = nostrblue_protocol::cashu_types::strip_cashu_uri_prefix(&trimmed);
        if stripped.starts_with("cashuA") || stripped.starts_with("cashuB") {
            is_previewing.set(true);
            let token_snapshot = trimmed.clone();
            let preview_input = stripped.to_string();
            let new_task = spawn(async move {
                crate::platform::timer::sleep_ms(300).await;
                match cashu::preview_token(preview_input).await {
                    Ok(p) => {
                        if token_string.read().trim() == token_snapshot {
                            preview.set(Some(p));
                            error_message.set(None);
                            is_previewing.set(false);
                        }
                    }
                    Err(e) => {
                        if token_string.read().trim() == token_snapshot {
                            preview.set(None);
                            error_message.set(Some(e));
                            is_previewing.set(false);
                        }
                    }
                }
            });
            preview_task.set(Some(new_task));
        } else {
            is_previewing.set(false);
        }
    };
    let mut do_receive = move || {
        let token = token_string.read().trim().to_string();
        if token.is_empty() {
            error_message.set(Some("Please paste a token string".to_string()));
            return;
        }
        is_receiving.set(true);
        error_message.set(None);
        success_message.set(None);
        show_trust_prompt.set(false);
        let is_online = *ONLINE_STATUS.read();
        let preview_snapshot = preview.read().clone();
        let session_gen = crate::stores::auth_store::session_generation();
        let toast_api = toast;
        spawn_forever_catch_unwind("cashu_receive_tokens", async move {
            if is_online {
                let options = ReceiveTokensOptions {
                    preimages: vec![],
                    require_dleq: false,
                };
                let outcome = cashu::receive_tokens_with_details(token, options).await;
                if !crate::stores::auth_store::session_current(session_gen) {
                    return;
                }
                match outcome {
                    Ok(summary) => {
                        let msg = format!(
                            "Successfully received {}!",
                            format_cashu_amount(summary.amount, &summary.unit)
                        );
                        let mounted = success_message
                            .try_write()
                            .map(|mut w| *w = Some(msg.clone()))
                            .is_ok();
                        if let Ok(mut w) = is_receiving.try_write() {
                            *w = false;
                        }
                        if let Ok(mut w) = token_string.try_write() {
                            *w = String::new();
                        }
                        if let Ok(mut w) = preview.try_write() {
                            *w = None;
                        }
                        if !mounted {
                            toast_api.success(
                                msg,
                                ToastOptions::new().duration(Duration::from_secs(4)),
                            );
                        }
                    }
                    Err(e) => {
                        let msg = format!("Failed to receive: {}", e);
                        let mounted = error_message
                            .try_write()
                            .map(|mut w| *w = Some(msg.clone()))
                            .is_ok();
                        if let Ok(mut w) = is_receiving.try_write() {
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
            } else {
                // Parse the token locally when offline so stored metadata has the
                // real mint URL, amount, and currency unit even if network preview did not run.
                let (mint_url, value, unit) = match preview_snapshot.as_ref() {
                    Some(p) => (p.mint_url.clone(), p.value, p.unit.clone()),
                    None => match cashu::parse_token_summary_offline(&token) {
                        Ok((m, v, u, _)) => (m, v, u),
                        Err(e) => {
                            if let Ok(mut w) = error_message.try_write() {
                                *w = Some(e);
                            }
                            if let Ok(mut w) = is_receiving.try_write() {
                                *w = false;
                            }
                            return;
                        }
                    },
                };
                let outcome = cashu::offline_receive::store_offline_token_unit(
                    token,
                    mint_url,
                    value,
                    unit.clone(),
                )
                .await;
                if !crate::stores::auth_store::session_current(session_gen) {
                    return;
                }
                match outcome {
                    Ok(()) => {
                        let msg = format!(
                            "Token saved for offline receive. Will be redeemed when back online. ({})",
                            format_cashu_amount(value, &unit)
                        );
                        let mounted = success_message
                            .try_write()
                            .map(|mut w| *w = Some(msg.clone()))
                            .is_ok();
                        if let Ok(mut w) = is_receiving.try_write() {
                            *w = false;
                        }
                        if let Ok(mut w) = token_string.try_write() {
                            *w = String::new();
                        }
                        if let Ok(mut w) = preview.try_write() {
                            *w = None;
                        }
                        if !mounted {
                            toast_api.info(
                                msg,
                                ToastOptions::new().duration(Duration::from_secs(4)),
                            );
                        }
                    }
                    Err(e) => {
                        let msg = format!("Failed to store offline token: {}", e);
                        let mounted = error_message
                            .try_write()
                            .map(|mut w| *w = Some(msg.clone()))
                            .is_ok();
                        if let Ok(mut w) = is_receiving.try_write() {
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
            }
        });
    };
    let on_receive = move |_| {
        let token = token_string.read().trim().to_string();
        if token.is_empty() {
            error_message.set(Some("Please paste a token string".to_string()));
            return;
        }
        // Synchronously check unknown-mint status before submitting so pasting
        // and clicking immediately within the 300ms preview debounce cannot bypass
        // the unknown-mint trust prompt.
        let untrusted_mint = if let Some(p) = preview.read().as_ref() {
            p.is_new_mint.then(|| p.mint_url.clone())
        } else {
            match cashu::parse_token_summary_offline(&token) {
                Ok((m, _, _, is_new)) => is_new.then_some(m),
                Err(e) => {
                    error_message.set(Some(e));
                    return;
                }
            }
        };
        let prompt_open = *show_trust_prompt.read();
        if let Some(mint_url) = untrusted_mint
            && !prompt_open
        {
            trust_prompt_mint.set(Some(mint_url));
            show_trust_prompt.set(true);
            return;
        }
        do_receive();
    };
    let on_trust_and_receive = move |_| {
        show_trust_prompt.set(false);
        do_receive();
    };
    let on_cancel_trust = move |_| {
        show_trust_prompt.set(false);
    };
    let online = ONLINE_STATUS();
    rsx! {
        Modal {
            open: open,
            size: ModalSize::Md,
            class: "max-h-[90vh] overflow-y-auto scrollbar-styled".to_string(),
            on_close: move |_| {
                on_close.call(());
            },
            div { class: "px-6 py-4 border-b border-border flex items-center justify-between",
                DialogTitle { class: "text-xl font-bold", "Receive Tokens" }
                button {
                    r#type: "button",
                    aria_label: "Close",
                    class: "p-1.5 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                    onclick: move |_| on_close.call(()),
                    XIcon { class: "w-5 h-5".to_string() }
                }
            }
            div { class: "p-6 space-y-4",
                div {
                    div { class: "flex items-center justify-between mb-2",
                        label { class: "block text-sm font-semibold", "Paste Token String" }
                        button {
                            r#type: "button",
                            class: "px-2.5 py-1 border border-border rounded-lg text-xs hover:bg-accent transition inline-flex items-center gap-1.5 cursor-pointer",
                            onclick: move |_| show_scanner.set(true),
                            CameraIcon { class: "w-3.5 h-3.5".to_string() }
                            "Scan QR"
                        }
                    }
                    textarea {
                        class: "w-full px-4 py-3 bg-background border border-border rounded-lg font-mono text-sm min-h-[120px]",
                        placeholder: "cashuA...",
                        value: token_string.read().clone(),
                        oninput: on_token_change,
                        disabled: *is_receiving.read(),
                    }
                    p { class: "text-xs text-muted-foreground mt-2",
                        "Paste a Cashu token string — or scan one (animated QR supported)"
                    }
                }
                if *is_previewing.read() {
                    div { class: "bg-accent/50 border border-border rounded-lg p-4",
                        div { class: "flex items-center gap-2 text-muted-foreground",
                            div { class: "animate-spin w-4 h-4 border-2 border-current border-t-transparent rounded-full" }
                            span { class: "text-sm", "Analyzing token..." }
                        }
                    }
                }
                if let Some(p) = preview.read().as_ref() {
                    div { class: "bg-gradient-to-r from-blue-500/10 to-purple-500/10 border border-blue-500/30 rounded-lg p-4 space-y-3",
                        div { class: "flex items-center justify-between",
                            span { class: "text-sm text-muted-foreground", "Token Value" }
                            span { class: "text-2xl font-bold text-blue-500 font-mono tabular-nums",
                                "{format_cashu_amount(p.value, &p.unit)}"
                            }
                        }
                        div { class: "space-y-2 text-sm",
                            div { class: "flex items-center justify-between",
                                span { class: "text-muted-foreground", "Mint" }
                                span {
                                    class: "font-mono text-xs truncate max-w-[200px]",
                                    title: "{p.mint_url}",
                                    "{p.mint_url}"
                                }
                            }
                            if p.is_new_mint {
                                div { class: "flex items-center gap-1.5",
                                    span { class: "text-xs px-1.5 py-0.5 rounded bg-amber-500/20 text-amber-600 dark:text-amber-400 font-medium",
                                        "New mint — not in your wallet yet"
                                    }
                                }
                            }
                            div { class: "flex items-center justify-between",
                                span { class: "text-muted-foreground", "Proofs" }
                                span { "{p.proof_count}" }
                            }
                            if let Some(fee) = p.redeem_fee.filter(|&f| f > 0) {
                                div { class: "flex items-center justify-between",
                                    span { class: "text-muted-foreground", "Estimated fee" }
                                    span { class: "font-mono text-xs text-amber-600 dark:text-amber-400 tabular-nums",
                                        "{format_cashu_amount(fee, &p.unit)}"
                                    }
                                }
                            }
                            if let Some(memo) = &p.memo {
                                {
                                    let sanitized_memo = ammonia::clean_text(memo);
                                    rsx! {
                                        div { class: "flex items-start justify-between",
                                            span { class: "text-muted-foreground", "Memo" }
                                            span { class: "text-right max-w-[200px] italic", "\"{sanitized_memo}\"" }
                                        }
                                    }
                                }
                            }
                            if let Some(lock_info) = &p.p2pk_locked {
                                div { class: "flex items-center gap-2 pt-1",
                                    span { class: "text-base", "\u{1f512}" }
                                    if lock_info.is_ours {
                                        span { class: "text-green-600 dark:text-green-400 font-medium text-sm",
                                            if lock_info.is_p2bk { "Locked to you (P2BK)" } else { "Locked to you" }
                                        }
                                    } else {
                                        span { class: "text-amber-600 dark:text-amber-400 font-medium text-sm",
                                            if lock_info.is_p2bk { "P2BK locked" } else { "Locked to another key" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                if *show_trust_prompt.read() {
                    div { class: "bg-amber-500/10 border border-amber-500/30 rounded-xl p-4 space-y-3",
                        h4 { class: "text-sm font-semibold text-amber-700 dark:text-amber-300",
                            "Unknown Mint"
                        }
                        p { class: "text-sm text-muted-foreground",
                            "This token is from a mint not in your wallet:"
                        }
                        if let Some(mint_url) = preview
                            .read()
                            .as_ref()
                            .map(|p| p.mint_url.clone())
                            .or_else(|| trust_prompt_mint.read().clone())
                        {
                            p { class: "text-xs font-mono break-all bg-background rounded p-2",
                                "{mint_url}"
                            }
                        }
                        p { class: "text-xs text-muted-foreground",
                            "Adding unknown mints carries risk. Only proceed if you trust this mint."
                        }
                        div { class: "flex gap-2",
                            button {
                                class: "flex-1 px-3 py-2 text-sm bg-amber-500 hover:bg-amber-600 text-white rounded-lg transition font-medium",
                                onclick: on_trust_and_receive,
                                "Add & Receive"
                            }
                            button {
                                class: "flex-1 px-3 py-2 text-sm border border-border rounded-lg hover:bg-accent transition",
                                onclick: on_cancel_trust,
                                "Cancel"
                            }
                        }
                    }
                }
                if let Some(msg) = success_message.read().as_ref() {
                    div { class: "bg-emerald-500/10 border border-emerald-500/30 rounded-xl p-4",
                        div { class: "flex items-start gap-3",
                            crate::components::icons::CheckCircleIcon { class: "w-5 h-5 text-emerald-500 shrink-0 mt-0.5".to_string() }
                            div {
                                p { class: "text-sm text-emerald-700 dark:text-emerald-300",
                                    "{msg}"
                                }
                            }
                        }
                    }
                }
                if let Some(msg) = error_message.read().as_ref() {
                    div { class: "bg-destructive/10 border border-destructive/30 rounded-xl p-4",
                        div { class: "flex items-start gap-3",
                            crate::components::icons::AlertTriangleIcon { class: "w-5 h-5 text-destructive shrink-0 mt-0.5".to_string() }
                            div {
                                p { class: "text-sm text-destructive",
                                    "{msg}"
                                }
                            }
                        }
                    }
                }
                div { class: "bg-accent/50 rounded-lg p-4",
                    h4 { class: "text-sm font-semibold mb-2", "How it works:" }
                    ul { class: "text-sm text-muted-foreground space-y-1",
                        li { "1. Paste the token string from sender" }
                        li { "2. Token is validated and decoded" }
                        li { "3. DLEQ signatures are verified (NUT-12)" }
                        li { "4. Proofs are redeemed at the mint" }
                        li { "5. New token event is created (kind 7375)" }
                        li { "6. Balance is updated" }
                    }
                }
            }
            div { class: "px-6 py-4 border-t border-border flex gap-3",
                button {
                    class: "flex-1 px-4 py-3 bg-accent hover:bg-accent/80 rounded-lg transition",
                    onclick: move |_| on_close.call(()),
                    "Cancel"
                }
                button {
                    class: if *is_receiving.read() || token_string.read().is_empty() || *show_trust_prompt.read() { "flex-1 px-4 py-3 bg-blue-500 text-white font-semibold rounded-lg transition opacity-50 cursor-not-allowed" } else { "flex-1 px-4 py-3 bg-blue-500 hover:bg-blue-600 text-white font-semibold rounded-lg transition" },
                    disabled: *is_receiving.read() || token_string.read().is_empty() || *show_trust_prompt.read(),
                    onclick: on_receive,
                    if *is_receiving.read() {
                        "Receiving..."
                    } else if !online {
                        "Receive Offline"
                    } else {
                        "Receive Tokens"
                    }
                }
            }
        }
        if *show_scanner.read() {
            crate::components::qr_scanner::QrLiveScanner {
                hint: "Point at a Cashu QR — animated codes reassemble automatically".to_string(),
                on_close: move |_| show_scanner.set(false),
                on_scan: move |decoded: String| {
                    show_scanner.set(false);
                    // Feed the decoded token through the same preview flow
                    // as pasting (reimplemented here because on_token_change
                    // is tied to the textarea's FormEvent).
                    let trimmed = decoded.trim().to_string();
                    let stripped = nostrblue_protocol::cashu_types::strip_cashu_uri_prefix(&trimmed)
                        .to_string();
                    if !(stripped.starts_with("cashuA") || stripped.starts_with("cashuB")) {
                        error_message.set(Some("Scanned code is not a Cashu token".to_string()));
                        return;
                    }
                    token_string.set(stripped.clone());
                    preview.set(None);
                    trust_prompt_mint.set(None);
                    show_trust_prompt.set(false);
                    error_message.set(None);
                    if let Some(task) = preview_task.peek().as_ref() {
                        task.cancel();
                    }
                    is_previewing.set(true);
                    let new_task = spawn(async move {
                        match cashu::preview_token(stripped.clone()).await {
                            Ok(p) => {
                                if token_string.read().trim() == stripped {
                                    preview.set(Some(p));
                                    error_message.set(None);
                                    is_previewing.set(false);
                                }
                            }
                            Err(e) => {
                                if token_string.read().trim() == stripped {
                                    preview.set(None);
                                    error_message.set(Some(e));
                                    is_previewing.set(false);
                                }
                            }
                        }
                    });
                    preview_task.set(Some(new_task));
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::is_ur_fragment;

    #[test]
    fn ur_fragment_detection_triggers_live_scanner_path() {
        assert!(is_ur_fragment("ur:bytes/1-5/lpadao"));
        assert!(is_ur_fragment("  UR:BYTES/2-5/abc "));
        assert!(!is_ur_fragment("cashuBo2Ft..."));
        assert!(!is_ur_fragment("cashuAeyJ0b2tlbiI6W119"));
        assert!(!is_ur_fragment(""));
    }
}
