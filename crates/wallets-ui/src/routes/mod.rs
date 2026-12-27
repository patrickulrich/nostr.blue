pub use nostrblue_shared_ui::ports::MobileMenuAvatarTrigger;

#[cfg(feature = "bch")]
pub mod bch_wallet;
#[cfg(feature = "cashu")]
pub mod cashu_wallet;
#[cfg(feature = "scruple")]
pub mod scruple_wallet;
#[cfg(feature = "spark")]
pub mod spark_wallet;

pub mod sidebar {
    pub use nostrblue_shared_ui::ports::MobileMenuAvatarTrigger;
}

#[cfg(feature = "bch")]
pub use bch_wallet::BchWallet;
#[cfg(feature = "cashu")]
pub use cashu_wallet::CashuWallet;
#[cfg(feature = "scruple")]
pub use scruple_wallet::ScrupleWallet;
#[cfg(feature = "spark")]
pub use spark_wallet::SparkWallet;
