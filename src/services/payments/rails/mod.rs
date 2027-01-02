//! Modular per-rail payment evaluators and executors.

#[cfg(feature = "bch")]
pub use nostrblue_wallets_ui::services::payments::rails::bch_onchain;
#[cfg(feature = "cashu")]
pub use nostrblue_wallets_ui::services::payments::rails::cashu;
pub use nostrblue_core::services::payments::lightning_rails as lightning;
pub use nostrblue_core::services::payments::lightning_dispatch;
pub mod pay_later;
pub mod payto;
#[cfg(feature = "scruple")]
pub use nostrblue_wallets_ui::services::payments::rails::scruple_ecash;
#[cfg(feature = "scruple")]
pub use nostrblue_wallets_ui::services::payments::rails::scruple_onchain;
#[cfg(feature = "spark")]
pub use nostrblue_wallets_ui::services::payments::rails::spark;
