//! P2P Order Status Badge Component
//!
//! Color-coded status indicator for NIP-69 P2P orders
use crate::components::icons::{BitcoinIcon, BoltIcon, GlobeIcon, WalletIcon};
use crate::utils::nip69::{Layer, Network, OrderStatus, OrderType};
use dioxus::prelude::*;
/// Status badge with color-coded styling
#[component]
pub fn P2PStatusBadge(status: OrderStatus) -> Element {
    let (class, label) = match status {
        OrderStatus::Pending => (
            "bg-yellow-500/20 text-yellow-600 dark:text-yellow-400",
            "Pending",
        ),
        OrderStatus::InProgress => (
            "bg-blue-500/20 text-blue-600 dark:text-blue-400",
            "In Progress",
        ),
        OrderStatus::Success => (
            "bg-green-500/20 text-green-600 dark:text-green-400",
            "Completed",
        ),
        OrderStatus::CompletedByAdmin => (
            "bg-green-500/20 text-green-600 dark:text-green-400",
            "Completed (Admin)",
        ),
        OrderStatus::Canceled => (
            "bg-gray-500/20 text-gray-600 dark:text-gray-400",
            "Canceled",
        ),
        OrderStatus::Expired => ("bg-red-500/20 text-red-600 dark:text-red-400", "Expired"),
        OrderStatus::Unknown => (
            "bg-muted text-muted-foreground",
            "Unknown",
        ),
    };
    rsx! {
        span { class: "px-2 py-0.5 text-xs font-medium rounded-full {class}", "{label}" }
    }
}
/// Order type badge (Buy/Sell)
#[component]
pub fn P2PTypeBadge(order_type: OrderType) -> Element {
    let (class, label) = match order_type {
        OrderType::Buy => ("bg-green-500/20 text-green-600 dark:text-green-400", "BUY"),
        OrderType::Sell => ("bg-red-500/20 text-red-600 dark:text-red-400", "SELL"),
    };
    rsx! {
        span { class: "px-2 py-1 text-xs font-bold rounded {class}", "{label}" }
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
