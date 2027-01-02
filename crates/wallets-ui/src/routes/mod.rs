pub use nostrblue_shared_ui::ports::MobileMenuAvatarTrigger;

#[cfg(any(feature = "cashu", feature = "scruple", feature = "bch", feature = "spark"))]
pub mod wallet_hub;

pub mod sidebar {
    pub use nostrblue_shared_ui::ports::MobileMenuAvatarTrigger;
}

#[cfg(any(feature = "cashu", feature = "scruple", feature = "bch", feature = "spark"))]
pub use wallet_hub::WalletHub;
