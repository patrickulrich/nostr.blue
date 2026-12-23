//! Inline Scruple (`scashA...`) SIP-0002 eCash Token Card Component.
//!
//! Works across every build flavor (including Play Store):
//! - Performs zero-network offline decoding via `nostrblue_protocol::scruple_tips::decode_token_v1_offline`
//! - Displays amount (`℈` / exact `grains`), short federation ID, P2PK vs Bearer badge, and memo
//! - On Scruple-enabled builds (`feature = "scruple"`): exposes 1-click **Claim to Scruple Wallet**
//!   performing mandatory swap-on-receipt (`scruple::receive_ecash_token`).

use dioxus::prelude::*;
use nostrblue_protocol::scruple_tips::{
    decode_scash_token_offline, format_grains_exact, format_scruple_auto,
};

use crate::components::copy_button::CopyButton;
#[cfg(feature = "scruple")]
use crate::components::icons::CheckCircleIcon;
use crate::components::icons::ScrupleIcon;

#[cfg(feature = "scruple")]
#[derive(Clone, Debug, PartialEq)]
enum ClaimStatus {
    Idle,
    Claiming,
    Claimed(u64),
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
    let decoded = use_memo(move || decode_scash_token_offline(&token_for_memo).ok());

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
    let is_p2pk = parsed.notes.iter().any(|n| n.p2pk_lock.is_some());
    let lock_label = if is_p2pk { "P2PK Locked" } else { "Bearer" };
    let fed_short = short_fed(&parsed.fed_id_hex());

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
                            span { class: "text-sm font-bold font-mono text-foreground",
                                "{format_scruple_auto(total)}"
                            }
                            span { class: "text-[10px] font-medium px-1.5 py-0.5 rounded-full bg-teal-500/12 text-teal-700 dark:text-teal-300",
                                "{lock_label}"
                            }
                        }
                        p { class: "text-[11px] font-mono text-muted-foreground truncate",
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
                        match claim_status.read().clone() {
                            ClaimStatus::Claimed(amt) => rsx! {
                                span { class: "inline-flex items-center gap-1 text-xs font-semibold text-emerald-600 dark:text-emerald-400",
                                    CheckCircleIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Claimed {format_scruple_auto(amt)}"
                                }
                            },
                            ClaimStatus::Claiming => rsx! {
                                span { class: "text-xs font-medium text-teal-600 dark:text-teal-400",
                                    "Proving STARK & claiming…"
                                }
                            },
                            _ => rsx! {
                                if has_signer {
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
                                                    Err(err) => claim_status.set(ClaimStatus::Failed(err)),
                                                }
                                            });
                                        },
                                        "Claim in Scruple Wallet"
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
