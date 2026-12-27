//! Cashu Token Card Component
//!
//! Renders an interactive card for Cashu ecash tokens found in note content.
//! Supports both V3 (cashuA) and V4 (cashuB) token formats.
use crate::components::icons::WalletIcon;
use crate::stores::nostr_client::HAS_SIGNER;
use cdk::nuts::CurrencyUnit;
use crate::platform::spawn::spawn_forever_catch_unwind;
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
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
    let mut confirm_untrusted_mint = use_signal(|| false);
    let mut copied = use_signal(|| false);
    let toast = consume_toast();
    let has_signer = use_memo(move || *HAS_SIGNER.read());
    let token_for_memo = token.clone();
    let parsed = use_memo(move || parse_token(&token_for_memo));
    let mut execute_claim = {
        let token = token.clone();
        let unit_for_claim = parsed
            .read()
            .as_ref()
            .map(|info| unit_display(&info.unit).to_string())
            .unwrap_or_else(|| "sats".to_string());
        let toast_api = toast;
        move || {
            if !matches!(
                *claim_state.read(),
                ClaimState::Idle | ClaimState::Failed(_)
            ) {
                return;
            }
            confirm_untrusted_mint.set(false);
            let token = token.clone();
            let unit = unit_for_claim.clone();
            claim_state.set(ClaimState::Claiming);
            let session_gen = crate::stores::auth_store::session_generation();
            spawn_forever_catch_unwind("cashu_token_card_claim", async move {
                let outcome = crate::stores::cashu::receive_tokens(token).await;
                if !crate::stores::auth_store::session_current(session_gen) {
                    return;
                }
                match outcome {
                    Ok(amount) => {
                        log::info!("Successfully claimed {} {}", amount, unit);
                        let mounted = claim_state
                            .try_write()
                            .map(|mut guard| *guard = ClaimState::Success(amount, unit.clone()))
                            .is_ok();
                        if !mounted {
                            toast_api.success(
                                format!("Claimed {amount} {unit}"),
                                ToastOptions::new().duration(Duration::from_secs(4)),
                            );
                        }
                    }
                    Err(e) => {
                        log::error!("Failed to claim token: {}", e);
                        let mounted = claim_state
                            .try_write()
                            .map(|mut guard| *guard = ClaimState::Failed(e.clone()))
                            .is_ok();
                        if !mounted {
                            toast_api.error(
                                format!("Failed to claim token: {e}"),
                                ToastOptions::new().duration(Duration::from_secs(5)),
                            );
                        }
                    }
                }
            });
        }
    };
    let handle_claim = {
        let mint_for_check = parsed
            .read()
            .as_ref()
            .map(|info| info.mint_url.clone())
            .unwrap_or_default();
        let mut execute_claim = execute_claim.clone();
        move |e: MouseEvent| {
            e.stop_propagation();
            if !matches!(
                *claim_state.read(),
                ClaimState::Idle | ClaimState::Failed(_)
            ) {
                return;
            }
            let is_known_mint = !mint_for_check.is_empty()
                && crate::stores::cashu::get_mints()
                    .iter()
                    .any(|m| crate::stores::cashu::mint_matches(m, &mint_for_check));
            if !is_known_mint && !*confirm_untrusted_mint.read() {
                confirm_untrusted_mint.set(true);
                return;
            }
            execute_claim();
        }
    };
    #[cfg(feature = "external_payment_uris")]
    let handle_wallet = {
        let wallet_token = token.clone();
        let toast_api = toast;
        move |e: MouseEvent| {
            e.stop_propagation();
            // Standard Cashu URI scheme is `cashu:<token>` (not `cashu://`).
            let url = format!("cashu:{}", wallet_token);
            spawn_forever_catch_unwind("cashu_token_card_open_wallet", async move {
                if let Err(err) = crate::platform::payto::open_payment_uri(&url).await {
                    log::warn!("Failed to open external Cashu wallet URI: {}", err);
                    toast_api.error(
                        "Could not open external wallet".to_string(),
                        ToastOptions::new().duration(Duration::from_secs(3)),
                    );
                }
            });
        }
    };
    let handle_copy = {
        let token = token.clone();
        let toast_api = toast;
        move |e: MouseEvent| {
            e.stop_propagation();
            let token = token.clone();
            spawn_forever_catch_unwind("cashu_token_card_copy", async move {
                match copy_to_clipboard(&token).await {
                    Ok(_) => {
                        if let Ok(mut guard) = copied.try_write() {
                            *guard = true;
                        }
                        crate::platform::timer::sleep_ms(2000).await;
                        if let Ok(mut guard) = copied.try_write() {
                            *guard = false;
                        }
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
                if *confirm_untrusted_mint.read() {
                    div { class: "mb-3 p-3 bg-amber-500/15 border border-amber-500/35 rounded-xl text-center text-xs space-y-2",
                        p { class: "font-semibold text-amber-800 dark:text-amber-300",
                            "Unknown mint: {mint_display}"
                        }
                        p { class: "text-muted-foreground",
                            "This mint is not in your wallet yet. Only claim if you trust it."
                        }
                        div { class: "flex items-center justify-center gap-2 pt-1",
                            button {
                                r#type: "button",
                                class: "px-3 py-1.5 bg-amber-600 hover:bg-amber-700 text-white rounded-full font-medium transition cursor-pointer",
                                onclick: move |e: MouseEvent| {
                                    e.stop_propagation();
                                    execute_claim();
                                },
                                "Trust & Claim"
                            }
                            button {
                                r#type: "button",
                                class: "px-3 py-1.5 bg-card border border-border hover:bg-accent rounded-full font-medium transition cursor-pointer",
                                onclick: move |e: MouseEvent| {
                                    e.stop_propagation();
                                    confirm_untrusted_mint.set(false);
                                },
                                "Cancel"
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
                    {
                        #[cfg(feature = "external_payment_uris")]
                        {
                            rsx! {
                                button {
                                    r#type: "button",
                                    class: "px-4 py-2 bg-amber-500/15 text-amber-700 dark:text-amber-300 hover:bg-amber-500/25 rounded-full text-sm font-medium transition cursor-pointer",
                                    onclick: handle_wallet,
                                    "Wallet"
                                }
                            }
                        }
                        #[cfg(not(feature = "external_payment_uris"))]
                        {
                            rsx! {}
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
