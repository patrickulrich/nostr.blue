//! Cashu Token Card Component
//!
//! Renders an interactive card for Cashu ecash tokens found in note content.
//! Supports both V3 (cashuA) and V4 (cashuB) token formats.
use crate::components::icons::WalletIcon;
use crate::stores::nostr_client::HAS_SIGNER;
use cdk::nuts::CurrencyUnit;
use dioxus::prelude::*;
use dioxus_core::spawn_forever;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use std::str::FromStr;
use std::time::Duration;
/// State machine for token claim operations
#[derive(Clone, Debug, PartialEq)]
enum ClaimState {
    Idle,
    Claiming,
    Success(u64, String),
    Failed(String),
}
/// Returns pluralized display string for currency unit.
/// CDK's CurrencyUnit::Display returns lowercase singular (sat, msat, usd, eur)
/// but nostr.blue uses plural forms for sats/msats.
fn unit_display(unit: &CurrencyUnit) -> &'static str {
    match unit {
        CurrencyUnit::Sat => "sats",
        CurrencyUnit::Msat => "msats",
        CurrencyUnit::Usd => "USD",
        CurrencyUnit::Eur => "EUR",
        CurrencyUnit::Auth => "auth",
        CurrencyUnit::Custom(_) => "tokens",
        _ => "units",
    }
}

use crate::platform::clipboard::copy_to_clipboard;
use crate::utils::format::display_server_url;

/// A mint's host, as a wallet shows its mints: the URL without its scheme
/// and path.
fn mint_host(url: &str) -> String {
    display_server_url(url)
        .split('/')
        .next()
        .unwrap_or(url)
        .to_string()
}
/// Parsed token information
#[derive(Clone, PartialEq)]
struct ParsedTokenInfo {
    amount: u64,
    mint_url: String,
    unit: CurrencyUnit,
}
/// Parse a Cashu token string
fn parse_token(token: &str) -> Option<ParsedTokenInfo> {
    use cdk::nuts::Token;
    let parsed = Token::from_str(token).ok()?;
    let amount = parsed.value().ok()?;
    let mint_url = parsed.mint_url().ok()?.to_string();
    let unit = parsed.unit().unwrap_or_default();
    Some(ParsedTokenInfo {
        amount: u64::from(amount),
        mint_url,
        unit,
    })
}
/// Cashu Token Card Component
///
/// Renders an interactive card for Cashu ecash tokens with:
/// - Amount and mint display
/// - Claim button (redeems to user's NIP-60 wallet)
/// - Wallet button (opens in external wallet)
/// - Copy button (copies token to clipboard)
#[component]
pub fn CashuTokenCard(token: String) -> Element {
    let mut claim_state = use_signal(|| ClaimState::Idle);
    let mut copied = use_signal(|| false);
    let toast = consume_toast();
    let has_signer = use_memo(move || *HAS_SIGNER.read());
    let token_for_memo = token.clone();
    let parsed = use_memo(move || parse_token(&token_for_memo));
    let handle_claim = {
        let token = token.clone();
        let unit_for_claim = parsed
            .read()
            .as_ref()
            .map(|info| unit_display(&info.unit).to_string())
            .unwrap_or_else(|| "sats".to_string());
        move |e: MouseEvent| {
            e.stop_propagation();
            if !matches!(
                *claim_state.read(),
                ClaimState::Idle | ClaimState::Failed(_)
            ) {
                return;
            }
            let token = token.clone();
            let unit = unit_for_claim.clone();
            claim_state.set(ClaimState::Claiming);
            spawn_forever(async move {
                match crate::stores::cashu::receive_tokens(token).await {
                    Ok(amount) => {
                        log::info!("Successfully claimed {} {}", amount, unit);
                        claim_state.set(ClaimState::Success(amount, unit));
                    }
                    Err(e) => {
                        log::error!("Failed to claim token: {}", e);
                        claim_state.set(ClaimState::Failed(e));
                    }
                }
            });
        }
    };
    let handle_wallet = {
        #[allow(unused_variables)]
        let wallet_token = token.clone();
        move |e: MouseEvent| {
            e.stop_propagation();
            #[cfg(feature = "web")]
            {
                if let Some(window) = web_sys::window() {
                    let url = format!("cashu://{}", wallet_token);
                    let _ = window.open_with_url_and_target(&url, "_blank");
                }
            }
        }
    };
    let handle_copy = {
        let token = token.clone();
        let toast_api = toast;
        move |e: MouseEvent| {
            e.stop_propagation();
            let token = token.clone();
            spawn_forever(async move {
                match copy_to_clipboard(&token).await {
                    Ok(_) => {
                        copied.set(true);
                        crate::platform::timer::sleep_ms(2000).await;
                        copied.set(false);
                    }
                    Err(e) => {
                        log::warn!("Failed to copy to clipboard: {:?}", e);
                        toast_api.error(
                            "Failed to copy".to_string(),
                            ToastOptions::new().duration(Duration::from_secs(2)),
                        );
                    }
                }
            });
        }
    };
    let parsed_info = parsed.read().clone();
    if let Some(info) = parsed_info {
        let mint_display = mint_host(&info.mint_url);
        let amount_display = crate::utils::format::format_sats_with_separator(info.amount);
        let unit_str = unit_display(&info.unit);
        rsx! {
            div {
                class: "my-2 p-4 bg-amber-500/10 border border-amber-500/25 rounded-2xl",
                onclick: move |e: MouseEvent| e.stop_propagation(),
                div { class: "flex items-center gap-2 mb-3",
                    div { class: "w-6 h-6 rounded-full bg-amber-500/15 text-amber-600 dark:text-amber-400 flex items-center justify-center shrink-0",
                        WalletIcon { class: "w-3.5 h-3.5".to_string() }
                    }
                    span { class: "text-sm font-semibold text-amber-700 dark:text-amber-300",
                        "Cashu"
                    }
                }
                div { class: "text-center mb-2",
                    span { class: "text-2xl font-bold text-foreground tabular-nums",
                        "{amount_display} {unit_str}"
                    }
                }
                div { class: "text-center mb-4",
                    span { class: "text-xs text-muted-foreground", "Mint: {mint_display}" }
                }
                if let ClaimState::Success(amount, unit) = &*claim_state.read() {
                    div { class: "mb-3 p-2.5 bg-emerald-500/12 border border-emerald-500/25 text-emerald-700 dark:text-emerald-300 rounded-xl text-center text-sm",
                        "Claimed {crate::utils::format::format_sats_with_separator(*amount)} {unit}!"
                    }
                }
                if let ClaimState::Failed(error_msg) = &*claim_state.read() {
                    {
                        let truncated = format!("{}...", crate::utils::format::safe_slice(error_msg, 47));
                        rsx! {
                            div {
                                class: "mb-3 p-2.5 bg-destructive/10 border border-destructive/25 text-destructive rounded-xl text-center text-sm cursor-help",
                                title: "{error_msg}",
                                p { class: "font-medium", "Failed to claim token" }
                                p { class: "text-xs opacity-75 mt-1", "{truncated}" }
                            }
                        }
                    }
                }
                div { class: "flex items-center justify-center gap-2",
                    match &*claim_state.read() {
                        ClaimState::Success(_, _) => rsx! {
                            button {
                                class: "px-4 py-2 bg-muted text-muted-foreground rounded-full text-sm font-medium cursor-not-allowed",
                                disabled: true,
                                "Claimed"
                            }
                        },
                        ClaimState::Claiming => rsx! {
                            button {
                                class: "px-4 py-2 bg-amber-500 text-white rounded-full text-sm font-medium opacity-75 cursor-wait",
                                disabled: true,
                                "Claiming..."
                            }
                        },
                        _ if !*has_signer.read() => rsx! {
                            button {
                                class: "px-4 py-2 bg-muted text-muted-foreground rounded-full text-sm font-medium cursor-not-allowed",
                                disabled: true,
                                title: "Sign in to claim",
                                "Claim"
                            }
                        },
                        _ => rsx! {
                            button {
                                class: "px-4 py-2 bg-amber-500 hover:bg-amber-600 text-white rounded-full text-sm font-medium transition cursor-pointer",
                                onclick: handle_claim,
                                "Claim"
                            }
                        },
                    }
                    if cfg!(feature = "web") {
                        button {
                            class: "px-4 py-2 bg-amber-500/15 text-amber-700 dark:text-amber-300 hover:bg-amber-500/25 rounded-full text-sm font-medium transition cursor-pointer",
                            onclick: handle_wallet,
                            "Wallet"
                        }
                    } else {
                        button {
                            class: "px-4 py-2 bg-amber-500/10 text-amber-700 dark:text-amber-300 rounded-full text-sm font-medium opacity-50 cursor-not-allowed",
                            disabled: true,
                            title: "Not supported on this platform",
                            "Wallet"
                        }
                    }
                    button {
                        class: "px-4 py-2 bg-amber-500/15 text-amber-700 dark:text-amber-300 hover:bg-amber-500/25 rounded-full text-sm font-medium transition cursor-pointer",
                        onclick: handle_copy,
                        if *copied.read() {
                            "Copied!"
                        } else {
                            "Copy"
                        }
                    }
                }
            }
        }
    } else {
        rsx! {
            div {
                class: "my-2 p-4 bg-amber-500/10 border border-amber-500/25 rounded-2xl",
                onclick: move |e: MouseEvent| e.stop_propagation(),
                div { class: "flex items-center gap-2 mb-3",
                    div { class: "w-6 h-6 rounded-full bg-amber-500/15 text-amber-600 dark:text-amber-400 flex items-center justify-center shrink-0",
                        WalletIcon { class: "w-3.5 h-3.5".to_string() }
                    }
                    span { class: "text-sm font-semibold text-amber-700 dark:text-amber-300",
                        "Cashu Token"
                    }
                }
                div { class: "text-center mb-3 text-sm text-muted-foreground",
                    "Unable to parse token"
                }
                div { class: "flex items-center justify-center",
                    button {
                        class: "px-4 py-2 bg-amber-500/15 text-amber-700 dark:text-amber-300 hover:bg-amber-500/25 rounded-full text-sm font-medium transition cursor-pointer",
                        onclick: handle_copy,
                        if *copied.read() {
                            "Copied!"
                        } else {
                            "Copy"
                        }
                    }
                }
            }
        }
    }
}
