//! Dual-Currency Price Display Component
//!
//! Renders the listing's native currency as the primary price (exact sats,
//! trimmed 8-decimal BTC, zero-decimal or 2-decimal fiat) paired with a live
//! secondary equivalent (`≈ 41,200 sats` for fiat listings, or `≈ $29.40` in
//! the user's preferred fiat currency for sats/BTC listings).

use crate::services::btc_price;
use crate::stores::settings_store;
use crate::utils::nip99::ProductPrice;
use dioxus::prelude::*;

#[component]
pub fn PriceDisplay(
    price: ProductPrice,
    #[props(default = false)] large: bool,
    #[props(default = true)] show_secondary: bool,
    #[props(default = false)] compact: bool,
    #[props(default = false)] from_prefix: bool,
) -> Element {
    // Subscribe to live BTC_PRICES, BCH_PRICES & display_currency so conversion updates reactively.
    use crate::services::btc_price::RateTableStoreExt;
    let _prices_tick = btc_price::BTC_PRICES.resolve().data().read().len();
    let _bch_prices_tick = btc_price::BCH_PRICES.resolve().data().read().len();
    let display_currency = settings_store::SETTINGS
        .read()
        .payments
        .display_currency
        .clone();

    let primary = if compact {
        price.display_compact()
    } else {
        price.display()
    };
    let primary_text = if from_prefix {
        format!("From {primary}")
    } else {
        primary
    };
    let secondary = if show_secondary {
        btc_price::format_secondary_price(price.amount, &price.currency, &display_currency)
    } else {
        None
    };

    let primary_cls = if large {
        "text-2xl font-bold tracking-tight text-foreground tabular-nums"
    } else if compact {
        "text-sm font-bold text-foreground tabular-nums"
    } else {
        "text-base font-bold text-foreground tabular-nums"
    };
    let secondary_cls = if large {
        "text-sm text-muted-foreground font-medium tabular-nums"
    } else {
        "text-xs text-muted-foreground tabular-nums"
    };

    rsx! {
        div { class: "flex flex-wrap items-baseline gap-x-2 gap-y-0.5",
            span { class: "{primary_cls}", "{primary_text}" }
            if let Some(sec) = secondary {
                span { class: "{secondary_cls}", "{sec}" }
            }
        }
    }
}
