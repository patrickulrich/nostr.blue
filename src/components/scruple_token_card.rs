//! Inline Scruple (`scashA...`) SIP-0002 eCash Token Card Component.
//!
//! Works across every build flavor (including Play Store):
//! - Uses a bounded 256-entry offline decode cache so scrolling feeds never re-run Base64url + BLAKE3
//! - Displays amount (`℈` / exact `grains`), short federation ID, lock type (Bearer, P2PK, or
//!   read-only `HTLC-locked eCash (not yet supported)` badge), and memo
//! - On Scruple-enabled builds (`feature = "scruple"`): gates 1-click Redeem on terms acceptance,
//!   distinguishes `Redeem` / `✓ Redeemed` / `Already Claimed` / `Locked to another wallet`.

use std::collections::{HashMap, VecDeque};
use std::sync::{LazyLock, Mutex};

use dioxus::prelude::*;
use nostrblue_protocol::scruple_tips::{
    decode_scash_token_offline, format_grains_exact, format_scruple_auto, DecodedScashToken,
};

use crate::components::copy_button::CopyButton;
#[cfg(feature = "scruple")]
use crate::components::icons::CheckCircleIcon;
use crate::components::icons::ScrupleIcon;
#[cfg(feature = "scruple")]
use crate::routes::Route;

const MAX_DECODE_CACHE: usize = 256;

#[derive(Default)]
struct TokenDecodeCache {
    map: HashMap<String, Option<DecodedScashToken>>,
    order: VecDeque<String>,
}

static TOKEN_DECODE_CACHE: LazyLock<Mutex<TokenDecodeCache>> =
    LazyLock::new(|| Mutex::new(TokenDecodeCache::default()));

fn decode_cached_token(raw: &str) -> Option<DecodedScashToken> {
    {
        let cache = TOKEN_DECODE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = cache.map.get(raw) {
            return entry.clone();
        }
    }
    let decoded = decode_scash_token_offline(raw).ok();
    let mut cache = TOKEN_DECODE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if cache.map.len() >= MAX_DECODE_CACHE
        && !cache.map.contains_key(raw)
        && let Some(evict) = cache.order.pop_front()
    {
        cache.map.remove(&evict);
    }
    cache.map.insert(raw.to_string(), decoded.clone());
    cache.order.push_back(raw.to_string());
    decoded
}

#[cfg(feature = "scruple")]
#[derive(Clone, Debug, PartialEq)]
enum ClaimStatus {
    Idle,
    Claiming,
    Claimed(u64),
    AlreadyClaimed,
    Failed(String),
}

fn short_fed(fed: &str) -> String {
    if fed.len() <= 14 {
        fed.to_string()
    } else {
        format!("{}…{}", &fed[..8], &fed[fed.len() - 6..])
    }
}

#[component]
pub fn ScrupleTokenCard(token: String) -> Element {
    let token_for_memo = token.clone();
    let decoded = use_memo(move || decode_cached_token(&token_for_memo));

    #[cfg(feature = "scruple")]
    let mut claim_status = use_signal(|| ClaimStatus::Idle);
    #[cfg(feature = "scruple")]
    let has_signer = *crate::stores::nostr_client::HAS_SIGNER.read();

    let Some(parsed) = decoded.read().clone() else {
        return rsx! {
            span { class: "text-xs text-muted-foreground font-mono break-all", "{token}" }
        };
    };

    let total = parsed.total_amount_grains().unwrap_or(0);
    let has_htlc = parsed
        .notes
        .iter()
        .any(|n| n.lock_desc.as_deref().is_some_and(|raw| raw.first() == Some(&0x02)));
    let is_p2pk = parsed.notes.iter().any(|n| n.p2pk_lock.is_some());
    let fed_short = short_fed(&parsed.fed_id_hex());

    #[cfg(feature = "scruple")]
    let locked_to_other = {
        use crate::stores::scruple::{ScrupleWalletStoreStoreExt, SCRUPLE_WALLET};
        let my_pk = SCRUPLE_WALLET.resolve().tip_sqisign_pk().read().clone();
        is_p2pk
            && my_pk.as_deref().is_some_and(|mine| {
                parsed.notes.iter().all(|n| {
                    n.p2pk_lock
                        .as_ref()
                        .is_some_and(|l| !l.receiver_pk_hex().eq_ignore_ascii_case(mine))
                })
            })
    };
    #[cfg(not(feature = "scruple"))]
    let locked_to_other = false;

    let lock_label = if has_htlc {
        "HTLC-locked eCash (not yet supported)"
    } else if locked_to_other {
        "Locked to another wallet"
    } else if is_p2pk {
        "P2PK Locked"
    } else {
        "Bearer"
    };

    rsx! {
        div {
            class: "my-2 rounded-xl border border-teal-500/30 bg-card p-3.5 space-y-2.5 max-w-md",
            onclick: move |e: MouseEvent| e.stop_propagation(),
            div { class: "flex items-start justify-between gap-2",
                div { class: "flex items-center gap-2 min-w-0",
                    div { class: "w-8 h-8 rounded-full bg-teal-500/12 text-teal-600 dark:text-teal-400 flex items-center justify-center shrink-0",
                        ScrupleIcon { class: "w-4 h-4".to_string() }
                    }
                    div { class: "min-w-0",
                        div { class: "flex items-center gap-1.5 flex-wrap",
                            span { class: "text-sm font-bold font-mono text-foreground tabular-nums",
                                "{format_scruple_auto(total)}"
                            }
                            span { class: "text-[10px] font-medium px-1.5 py-0.5 rounded-full bg-teal-500/12 text-teal-700 dark:text-teal-300",
                                "{lock_label}"
                            }
                        }
                        p { class: "text-[11px] font-mono text-muted-foreground truncate tabular-nums",
                            "Scruple eCash · {fed_short} · {format_grains_exact(total)}"
                        }
                    }
                }
            }

            if !parsed.memo.trim().is_empty() {
                p { class: "text-xs text-foreground/90 border-l-2 border-teal-500/50 pl-2",
                    "{parsed.memo}"
                }
            }

            div { class: "flex flex-wrap items-center gap-2 pt-0.5",
                {
                    #[cfg(feature = "scruple")]
                    {
                        let tok = token.clone();
                        let terms_ok = crate::stores::scruple::check_terms_accepted();
                        match claim_status.read().clone() {
                            ClaimStatus::Claimed(amt) => rsx! {
                                span { class: "inline-flex items-center gap-1 text-xs font-semibold text-emerald-600 dark:text-emerald-400",
                                    CheckCircleIcon { class: "w-3.5 h-3.5".to_string() }
                                    "✓ Redeemed {format_scruple_auto(amt)}"
                                }
                            },
                            ClaimStatus::AlreadyClaimed => rsx! {
                                span { class: "inline-flex items-center gap-1 text-xs font-medium text-muted-foreground",
                                    "Already Claimed"
                                }
                            },
                            ClaimStatus::Claiming => rsx! {
                                span { class: "text-xs font-medium text-teal-600 dark:text-teal-400",
                                    "Proving STARK & redeeming…"
                                }
                            },
                            _ => rsx! {
                                if has_signer && !has_htlc && !locked_to_other {
                                    if terms_ok {
                                        button {
                                            r#type: "button",
                                            class: "px-3 py-1.5 rounded-lg bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 transition cursor-pointer",
                                            onclick: move |e: MouseEvent| {
                                                e.stop_propagation();
                                                let raw = tok.clone();
                                                claim_status.set(ClaimStatus::Claiming);
                                                spawn(async move {
                                                    if !crate::stores::scruple::is_wallet_ready()
                                                        && let Err(err) = crate::stores::scruple::init_wallet().await
                                                    {
                                                        claim_status.set(ClaimStatus::Failed(err));
                                                        return;
                                                    }
                                                    match crate::stores::scruple::receive_ecash_token(&raw).await {
                                                        Ok(note) => claim_status.set(ClaimStatus::Claimed(note.amount)),
                                                        Err(err) => {
                                                            let low = err.to_ascii_lowercase();
                                                            if low.contains("already spent")
                                                                || low.contains("already been claimed")
                                                                || low.contains("already claimed")
                                                                || low.contains("4002")
                                                            {
                                                                claim_status.set(ClaimStatus::AlreadyClaimed);
                                                            } else {
                                                                claim_status.set(ClaimStatus::Failed(err));
                                                            }
                                                        }
                                                    }
                                                });
                                            },
                                            "Redeem"
                                        }
                                    } else {
                                        Link {
                                            to: Route::ScrupleWallet { tab: None },
                                            class: "px-3 py-1.5 rounded-lg bg-teal-600 text-white text-xs font-semibold hover:bg-teal-700 transition",
                                            "Set up Scruple Wallet"
                                        }
                                    }
                                }
                            },
                        }
                    }
                    #[cfg(not(feature = "scruple"))]
                    {
                        rsx! {}
                    }
                }
                CopyButton {
                    value: token.clone(),
                    label: Some("Copy Token".to_string()),
                    class: Some("px-2.5 py-1.5 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer inline-flex items-center gap-1".to_string()),
                    copied_class: Some("px-2.5 py-1.5 rounded-lg border border-emerald-500/40 bg-emerald-500/10 text-xs font-medium text-emerald-700 dark:text-emerald-300 transition inline-flex items-center gap-1".to_string()),
                    icon: true,
                }
            }

            {
                #[cfg(feature = "scruple")]
                {
                    if let ClaimStatus::Failed(ref err) = *claim_status.read() {
                        rsx! {
                            p { class: "text-[11px] text-destructive break-words", "{err}" }
                        }
                    } else {
                        rsx! {}
                    }
                }
                #[cfg(not(feature = "scruple"))]
                {
                    rsx! {}
                }
            }
        }
    }
}
