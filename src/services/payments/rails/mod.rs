//! Modular per-rail payment evaluators and executors.

pub mod bch_onchain;
#[cfg(feature = "cashu")]
pub mod cashu;
pub mod lightning;
pub use nostrblue_core::services::payments::lightning_dispatch;
pub mod pay_later;
pub mod payto;
pub mod scruple_ecash;
pub mod scruple_onchain;
#[cfg(feature = "spark")]
pub mod spark;
