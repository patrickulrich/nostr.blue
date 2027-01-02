pub use nostrblue_core::services::payments::lightning_dispatch;
pub use nostrblue_core::services::payments::lightning_rails as lightning;

#[cfg(feature = "bch")]
pub mod bch_onchain;
#[cfg(feature = "cashu")]
pub mod cashu;
#[cfg(feature = "scruple")]
pub mod scruple_ecash;
#[cfg(feature = "scruple")]
pub mod scruple_onchain;
#[cfg(feature = "spark")]
pub mod spark;
