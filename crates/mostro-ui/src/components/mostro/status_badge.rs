//! P2P Order Status Badge Component
//!
//! Color-coded status indicator for NIP-69 P2P orders
use crate::components::icons::{BitcoinIcon, BoltIcon, GlobeIcon, WalletIcon};
use crate::stores::mostro::i18n;
use crate::utils::nip69::{Layer, Network, OrderStatus, OrderType};
use dioxus::prelude::*;
/// Status badge with color-coded styling
#[component]
pub fn P2PStatusBadge(status: OrderStatus) -> Element {
    let (class, label) = match status {
        OrderStatus::Pending => (
            "bg-amber-500/15 text-amber-700 dark:text-amber-300",
            "Pending".to_string(),
        ),
        OrderStatus::InProgress => (
            "bg-blue-500/15 text-blue-700 dark:text-blue-300",
            "In Progress".to_string(),
        ),
        OrderStatus::Success => (
            "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300",
            "Completed".to_string(),
        ),
        OrderStatus::CompletedByAdmin => (
            "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300",
            "Completed (Admin)".to_string(),
        ),
        OrderStatus::Canceled => (
            "bg-muted text-muted-foreground",
            i18n::tr("mostro.canceled"),
        ),
        OrderStatus::Expired => (
            "bg-destructive/15 text-destructive",
            i18n::tr("mostro.expired"),
        ),
        OrderStatus::Unknown => (
            "bg-muted text-muted-foreground",
            "Unknown".to_string(),
        ),
    };
    rsx! {
        span { class: "px-2 py-0.5 text-xs font-medium rounded-full {class}", "{label}" }
    }
}
/// Taker-first order polarity badge:
/// - Maker `Sell` order → taker **BUY BTC** (Emerald)
/// - Maker `Buy` order → taker **SELL BTC** (Amber)
///
/// Never uses `destructive`/red for order direction; `destructive` is reserved
/// exclusively for errors, disputes, and bond slashes.
#[component]
pub fn P2PTypeBadge(order_type: OrderType) -> Element {
    let (class, label, title) = match order_type {
        OrderType::Sell => (
            "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 border border-emerald-500/30",
            "BUY BTC",
            "Maker sells BTC — take this order to buy BTC",
        ),
        OrderType::Buy => (
            "bg-amber-500/15 text-amber-700 dark:text-amber-300 border border-amber-500/30",
            "SELL BTC",
            "Maker buys BTC — take this order to sell BTC",
        ),
    };
    rsx! {
        span {
            class: "inline-flex items-center px-2 py-0.5 text-[11px] font-bold tracking-wide rounded-lg {class}",
            title: "{title}",
            "{label}"
        }
    }
}
/// Layer badge (Lightning/Onchain/Liquid/Cashu) using crisp SVG icons.
#[component]
pub fn P2PLayerBadge(layer: Layer) -> Element {
    let label = match layer {
        Layer::Lightning => "Lightning",
        Layer::Onchain => "On-chain",
        Layer::Liquid => "Liquid",
        Layer::Cashu => "Cashu",
    };
    rsx! {
        span { class: "inline-flex items-center gap-1 px-2 py-0.5 text-xs font-medium bg-muted text-foreground/85 rounded-full",
            match layer {
                Layer::Lightning => rsx! { BoltIcon { class: "w-3 h-3 text-amber-500 shrink-0".to_string() } },
                Layer::Onchain => rsx! { BitcoinIcon { class: "w-3 h-3 text-orange-500 shrink-0".to_string() } },
                Layer::Liquid => rsx! { GlobeIcon { class: "w-3 h-3 text-sky-500 shrink-0".to_string() } },
                Layer::Cashu => rsx! { WalletIcon { class: "w-3 h-3 text-purple-500 shrink-0".to_string() } },
            }
            span { "{label}" }
        }
    }
}
/// Network badge (Mainnet/Testnet/Signet)
#[component]
pub fn P2PNetworkBadge(network: Network) -> Element {
    let (class, label) = match network {
        Network::Mainnet => (
            "bg-orange-500/20 text-orange-600 dark:text-orange-400",
            "Mainnet",
        ),
        Network::Testnet => (
            "bg-purple-500/20 text-purple-600 dark:text-purple-400",
            "Testnet",
        ),
        Network::Signet => ("bg-cyan-500/20 text-cyan-600 dark:text-cyan-400", "Signet"),
        Network::Regtest => ("bg-zinc-500/20 text-zinc-600 dark:text-zinc-400", "Regtest"),
    };
    rsx! {
        span { class: "px-2 py-0.5 text-xs font-medium rounded {class}", "{label}" }
    }
}
