//! Uniform pre-send confirmation modal across wallet rails (`Modal` from `crates/ui`).
//!
//! Displays recipient, selected rail, net amount, estimated fee, total + fiat
//! equivalent, memo, and explicit risk/approval warnings before value moves.

use dioxus::prelude::*;

use crate::components::icons::{AlertTriangleIcon, ShieldIcon};
use crate::components::modal::ModalSize;
use crate::components::{Modal, UserAvatar, WotAuthorCue};
use crate::stores::profiles;
use crate::stores::ui::i18n::tr;

/// Structured details rendered inside [`PreSendReviewModal`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreSendReviewDetails {
    pub title: String,
    pub recipient_label: String,
    pub recipient_pubkey: Option<String>,
    pub rail_label: String,
    pub amount_display: String,
    pub fiat_display: Option<String>,
    pub fee_display: Option<String>,
    pub total_display: String,
    pub memo: Option<String>,
    pub warnings: Vec<String>,
    pub confirm_label: String,
}

#[component]
pub fn PreSendReviewModal(
    open: Signal<bool>,
    details: Option<PreSendReviewDetails>,
    #[props(default = false)]
    submitting: bool,
    on_confirm: EventHandler<()>,
    on_close: EventHandler<()>,
) -> Element {
    let Some(info) = details else {
        return rsx! {};
    };
    let recipient_profile = info
        .recipient_pubkey
        .as_deref()
        .and_then(profiles::get_cached_profile);

    rsx! {
        Modal {
            open,
            title: Some(info.title.clone()),
            size: Some(ModalSize::Md),
            dismissible: !submitting,
            on_close: Some(on_close),
            div { class: "p-4 sm:p-5 space-y-4",
                // Recipient & rail summary
                div { class: "rounded-xl border border-border bg-muted/40 p-3.5 space-y-2.5",
                    div { class: "flex items-center justify-between gap-2 text-xs text-muted-foreground",
                        span { "Recipient" }
                        span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-primary/10 text-primary font-semibold",
                            ShieldIcon { class: "w-3 h-3".to_string() }
                            "{info.rail_label}"
                        }
                    }
                    div { class: "flex items-center gap-2.5 min-w-0",
                        if let Some(ref pk) = info.recipient_pubkey {
                            UserAvatar {
                                picture: recipient_profile.as_ref().and_then(|p| p.picture.clone()),
                                name: recipient_profile
                                    .as_ref()
                                    .map(|p| p.get_display_name())
                                    .unwrap_or_else(|| info.recipient_label.clone()),
                                class: "w-8 h-8 rounded-full shrink-0".to_string(),
                                author_pubkey: Some(pk.clone()),
                            }
                        }
                        div { class: "min-w-0 flex-1",
                            div { class: "flex items-center gap-1.5 min-w-0",
                                span { class: "text-sm font-medium text-foreground break-all",
                                    "{info.recipient_label}"
                                }
                                if let Some(ref pk) = info.recipient_pubkey {
                                    WotAuthorCue { author_pubkey: pk.clone() }
                                }
                            }
                        }
                    }
                }

                // Amount / fee / total breakdown
                div { class: "rounded-xl border border-border bg-card p-3.5 space-y-2 text-sm",
                    div { class: "flex items-center justify-between gap-2",
                        span { class: "text-muted-foreground", "Amount" }
                        span { class: "font-mono font-semibold tabular-nums text-foreground",
                            "{info.amount_display}"
                        }
                    }
                    if let Some(ref fee) = info.fee_display {
                        div { class: "flex items-center justify-between gap-2 text-xs",
                            span { class: "text-muted-foreground", "Estimated Fee" }
                            span { class: "font-mono tabular-nums text-muted-foreground",
                                "{fee}"
                            }
                        }
                    }
                    div { class: "border-t border-border/70 pt-2 flex items-baseline justify-between gap-2",
                        span { class: "font-semibold text-foreground", "Total" }
                        div { class: "text-end",
                            div { class: "font-mono font-bold tabular-nums text-foreground",
                                "{info.total_display}"
                            }
                            if let Some(ref fiat) = info.fiat_display {
                                div { class: "text-xs text-muted-foreground tabular-nums",
                                    "≈ {fiat}"
                                }
                            }
                        }
                    }
                    if let Some(ref memo) = info.memo
                        && !memo.trim().is_empty()
                    {
                        div { class: "border-t border-border/70 pt-2 flex items-start justify-between gap-3 text-xs",
                            span { class: "text-muted-foreground shrink-0", "Memo" }
                            span { class: "text-foreground text-end break-words", "{memo}" }
                        }
                    }
                }

                // Risk / approval callouts
                if !info.warnings.is_empty() {
                    div { class: "rounded-xl border border-amber-500/35 bg-amber-500/10 p-3 space-y-1.5 text-xs text-amber-700 dark:text-amber-300",
                        for (idx, warn) in info.warnings.iter().enumerate() {
                            div { key: "{idx}", class: "flex items-start gap-2",
                                AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                                span { "{warn}" }
                            }
                        }
                    }
                }

                // Actions
                div { class: "flex items-center justify-end gap-2 pt-1",
                    button {
                        r#type: "button",
                        disabled: submitting,
                        class: "px-4 py-2 rounded-xl border border-border bg-background hover:bg-accent text-sm font-medium text-foreground transition cursor-pointer disabled:opacity-50",
                        onclick: move |_| on_close.call(()),
                        {tr("common.cancel")}
                    }
                    button {
                        r#type: "button",
                        disabled: submitting,
                        class: "px-4 py-2 rounded-xl bg-primary text-primary-foreground hover:bg-primary/90 text-sm font-semibold transition cursor-pointer disabled:opacity-50",
                        onclick: move |_| on_confirm.call(()),
                        if submitting { "Sending…" } else { "{info.confirm_label}" }
                    }
                }
            }
        }
    }
}
