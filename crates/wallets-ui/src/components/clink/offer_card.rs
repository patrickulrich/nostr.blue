//! Compact inline rich-content card rendered for `noffer1…` CLINK Offer
//! pointers inside Nostr notes, DMs, and articles.

use dioxus::prelude::*;
use nostrblue_protocol::clink::{ClinkPointerParser, OfferPriceType};
use nostrblue_protocol::nip99_commerce::format_sats_exact;

use super::ClinkOfferPaySheet;
use crate::components::icons::BoltIcon;
use crate::components::wallet_shared::truncate_middle;
use crate::components::CopyButton;
use crate::stores::ui::i18n::tr;

#[component]
pub fn ClinkOfferCard(offer_bech32: String) -> Element {
    let mut sheet_open = use_signal(|| false);
    let parsed = ClinkPointerParser::parse_offer(offer_bech32.trim());

    let (title, badge) = match parsed.as_ref() {
        Some(offer) => match (offer.price_type, offer.price_sats) {
            (OfferPriceType::Fixed, Some(sats)) => ("CLINK Lightning Offer", format_sats_exact(sats)),
            (OfferPriceType::Fixed, None) => ("CLINK Lightning Offer", "Fixed".to_string()),
            (OfferPriceType::Variable, _) => ("CLINK Lightning Offer", "Variable".to_string()),
            (OfferPriceType::Spontaneous, _) => ("CLINK Lightning Tip", "Any amount".to_string()),
        },
        None => ("CLINK Offer", "Invalid".to_string()),
    };

    rsx! {
        div {
            class: "my-2 rounded-2xl border border-orange-500/25 bg-card/85 p-3.5 flex flex-wrap items-center justify-between gap-3",
            onclick: move |evt| evt.stop_propagation(),
            div { class: "flex items-center gap-3 min-w-0",
                div { class: "w-9 h-9 rounded-full bg-orange-500/12 text-orange-600 dark:text-orange-400 flex items-center justify-center shrink-0",
                    BoltIcon { class: "w-4 h-4".to_string() }
                }
                div { class: "min-w-0",
                    div { class: "flex flex-wrap items-center gap-1.5",
                        span { class: "text-sm font-semibold text-foreground", "{title}" }
                        span { class: "px-2 py-0.5 rounded-full bg-orange-500/12 text-orange-700 dark:text-orange-300 text-[11px] font-semibold font-mono tabular-nums",
                            "{badge}"
                        }
                    }
                    div { class: "text-xs font-mono text-muted-foreground truncate",
                        "{truncate_middle(&offer_bech32, 14, 8)}"
                    }
                }
            }

            div { class: "flex items-center gap-1.5 shrink-0",
                CopyButton {
                    value: offer_bech32.clone(),
                    label: Some(tr("common.copy")),
                }
                if parsed.is_some() {
                    button {
                        r#type: "button",
                        class: "px-3 py-1.5 rounded-xl bg-orange-600 hover:bg-orange-500 text-white text-xs font-semibold transition cursor-pointer",
                        onclick: move |_| sheet_open.set(true),
                        "Pay Offer"
                    }
                }
            }

            if *sheet_open.read() {
                ClinkOfferPaySheet {
                    open: sheet_open,
                    offer_bech32: offer_bech32.clone(),
                    on_close: move |_| sheet_open.set(false),
                }
            }
        }
    }
}
