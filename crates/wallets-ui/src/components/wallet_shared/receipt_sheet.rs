//! Uniform transaction receipt slide-over drawer (`Sheet` from `crates/ui`)
//! displaying counterparty Nostr identity, linked note, amount/fee/fiat summary,
//! and collapsible technical metadata (preimage, txid, mint/server, explorer link).

use dioxus::prelude::*;

use super::format_relative_timestamp;
use crate::components::icons::{CheckCircleIcon, ExternalLinkIcon, XIcon};
use crate::components::{
    CopyButton, Sheet, SheetContent, SheetDescription, SheetHeader, SheetSide, SheetTitle,
    UserAvatar, WotAuthorCue,
};
use crate::stores::profiles;

/// Structured receipt data rendered inside [`TxReceiptSheet`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TxReceiptDetails {
    pub id: String,
    pub direction_label: String,
    pub status_label: String,
    pub is_incoming: bool,
    pub asset_badge: String,
    pub rail_label: String,
    pub amount_display: String,
    pub fiat_display: Option<String>,
    pub fee_display: Option<String>,
    pub timestamp: u64,
    pub memo: Option<String>,
    pub counterparty_pubkey: Option<String>,
    pub note_event_id: Option<String>,
    pub preimage: Option<String>,
    pub txid: Option<String>,
    pub mint_or_server: Option<String>,
    pub explorer_url: Option<String>,
}

#[component]
pub fn TxReceiptSheet(
    mut open: Signal<bool>,
    receipt: Option<TxReceiptDetails>,
    on_close: EventHandler<()>,
) -> Element {
    let is_open = *open.read();
    let Some(info) = receipt else {
        return rsx! {};
    };
    let counterparty = info
        .counterparty_pubkey
        .as_deref()
        .and_then(profiles::get_cached_profile);

    rsx! {
        Sheet {
            open: Some(is_open),
            on_open_change: move |next: bool| {
                open.set(next);
                if !next {
                    on_close.call(());
                }
            },
            SheetContent {
                side: SheetSide::Right,
                class: Some("w-full sm:max-w-md bg-background border-s border-border flex flex-col max-h-screen overflow-y-auto scrollbar-styled".to_string()),
                SheetHeader {
                    div { class: "flex items-center justify-between gap-2 p-4 border-b border-border",
                        div { class: "min-w-0",
                            SheetTitle { class: "text-base font-bold text-foreground",
                                "{info.direction_label} Receipt"
                            }
                            SheetDescription { class: "text-xs text-muted-foreground",
                                "{info.rail_label} · {format_relative_timestamp(info.timestamp)}"
                            }
                        }
                        button {
                            r#type: "button",
                            aria_label: "Close receipt",
                            class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                            onclick: move |_| {
                                open.set(false);
                                on_close.call(());
                            },
                            XIcon { class: "w-4 h-4".to_string() }
                        }
                    }
                }

                div { class: "p-4 sm:p-5 space-y-4 flex-1",
                    // Hero amount & status
                    div { class: "rounded-2xl border border-border bg-card p-4 text-center space-y-2",
                        div { class: "inline-flex items-center gap-1.5 px-2.5 py-0.5 rounded-full bg-emerald-500/12 text-emerald-600 dark:text-emerald-400 text-xs font-semibold",
                            CheckCircleIcon { class: "w-3.5 h-3.5".to_string() }
                            "{info.status_label}"
                        }
                        div {
                            class: if info.is_incoming {
                                "text-2xl font-bold font-mono tabular-nums text-emerald-600 dark:text-emerald-400"
                            } else {
                                "text-2xl font-bold font-mono tabular-nums text-foreground"
                            },
                            "{info.amount_display}"
                        }
                        if let Some(ref fiat) = info.fiat_display {
                            div { class: "text-xs text-muted-foreground tabular-nums",
                                "≈ {fiat}"
                            }
                        }
                        div { class: "flex items-center justify-center gap-2 pt-1 text-[11px] text-muted-foreground",
                            span { class: "px-2 py-0.5 rounded-full border border-border bg-background font-semibold",
                                "{info.asset_badge}"
                            }
                            span { "{info.rail_label}" }
                        }
                    }

                    // Counterparty Nostr profile card
                    if let Some(ref pk) = info.counterparty_pubkey {
                        div { class: "rounded-xl border border-border bg-card p-3.5 flex items-center justify-between gap-2.5",
                            Link {
                                to: crate::route_paths::profile(pk),
                                class: "flex items-center gap-2.5 min-w-0 hover:opacity-90 transition",
                                UserAvatar {
                                    picture: counterparty.as_ref().and_then(|p| p.picture.clone()),
                                    name: counterparty
                                        .as_ref()
                                        .map(|p| p.get_display_name())
                                        .unwrap_or_else(|| super::truncate_middle(pk, 8, 6)),
                                    class: "w-9 h-9 rounded-full shrink-0".to_string(),
                                    author_pubkey: Some(pk.clone()),
                                }
                                div { class: "min-w-0",
                                    div { class: "flex items-center gap-1.5",
                                        span { class: "text-sm font-semibold text-foreground truncate",
                                            {
                                                counterparty
                                                    .as_ref()
                                                    .map(|p| p.get_display_name())
                                                    .unwrap_or_else(|| super::truncate_middle(pk, 8, 6))
                                            }
                                        }
                                        WotAuthorCue { author_pubkey: pk.clone() }
                                    }
                                    div { class: "text-xs text-muted-foreground truncate font-mono",
                                        "{super::truncate_middle(pk, 10, 8)}"
                                    }
                                }
                            }
                        }
                    }

                    // Details rows
                    div { class: "rounded-xl border border-border bg-card divide-y divide-border/60 text-xs",
                        if let Some(ref fee) = info.fee_display {
                            div { class: "px-3.5 py-2.5 flex items-center justify-between gap-2",
                                span { class: "text-muted-foreground", "Network / Rail Fee" }
                                span { class: "font-mono tabular-nums text-foreground", "{fee}" }
                            }
                        }
                        if let Some(ref memo) = info.memo
                            && !memo.trim().is_empty()
                        {
                            div { class: "px-3.5 py-2.5 flex items-start justify-between gap-3",
                                span { class: "text-muted-foreground shrink-0", "Memo" }
                                span { class: "text-foreground text-end break-words", "{memo}" }
                            }
                        }
                        if let Some(ref note_id) = info.note_event_id {
                            div { class: "px-3.5 py-2.5 flex items-center justify-between gap-2",
                                span { class: "text-muted-foreground", "Linked Note" }
                                Link {
                                    to: crate::route_paths::note(note_id),
                                    class: "text-primary hover:underline font-mono",
                                    "{super::truncate_middle(note_id, 8, 6)}"
                                }
                            }
                        }
                    }

                    // Collapsible technical section
                    if info.preimage.is_some()
                        || info.txid.is_some()
                        || info.mint_or_server.is_some()
                        || info.explorer_url.is_some()
                    {
                        details { class: "rounded-xl border border-border bg-muted/30 p-3 text-xs space-y-2.5",
                            summary { class: "font-semibold text-foreground cursor-pointer select-none",
                                "Technical Details"
                            }
                            div { class: "space-y-2.5 pt-2",
                                if let Some(ref preimage) = info.preimage {
                                    div { class: "space-y-1",
                                        div { class: "flex items-center justify-between",
                                            span { class: "text-muted-foreground", "Payment Preimage" }
                                            CopyButton {
                                                value: preimage.clone(),
                                                label: Some("Copy".to_string()),
                                            }
                                        }
                                        p { class: "font-mono text-[11px] break-all text-foreground bg-background p-2 rounded-lg border border-border/60",
                                            "{preimage}"
                                        }
                                    }
                                }
                                if let Some(ref txid) = info.txid {
                                    div { class: "space-y-1",
                                        div { class: "flex items-center justify-between",
                                            span { class: "text-muted-foreground", "Transaction ID" }
                                            CopyButton {
                                                value: txid.clone(),
                                                label: Some("Copy".to_string()),
                                            }
                                        }
                                        p { class: "font-mono text-[11px] break-all text-foreground bg-background p-2 rounded-lg border border-border/60",
                                            "{txid}"
                                        }
                                    }
                                }
                                if let Some(ref mint) = info.mint_or_server {
                                    div { class: "space-y-1",
                                        span { class: "text-muted-foreground", "Mint / Server" }
                                        p { class: "font-mono text-[11px] break-all text-foreground",
                                            "{mint}"
                                        }
                                    }
                                }
                                if let Some(ref url) = info.explorer_url
                                    && nostrblue_protocol::is_valid_http_url(url)
                                {
                                    a {
                                        href: "{url}",
                                        target: "_blank",
                                        rel: "noopener noreferrer",
                                        class: "inline-flex items-center gap-1.5 text-primary hover:underline font-medium",
                                        ExternalLinkIcon { class: "w-3.5 h-3.5".to_string() }
                                        "View in Block Explorer"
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
