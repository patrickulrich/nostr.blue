//! Cashu wallet components
//!
//! This module contains all eCash/Cashu-related UI components
//! for the wallet functionality.
pub mod add_mint_modal;
pub mod create_request_modal;
pub mod mint_discovery_modal;
pub mod nutzap_inbox;
pub mod nutzap_settings_modal;
/// NUT-30 on-chain BTC deposit/withdrawal (capability-gated).
pub mod onchain_modal;
pub mod optimize_modal;
pub mod pay_request_modal;
pub mod receive_lightning_modal;
pub mod receive_modal;
pub mod send_lightning_modal;
pub mod send_modal;
pub mod setup_wizard;
pub mod token_card;
pub mod transfer_modal;
pub mod unit_input;
pub mod upgrade_banner;
pub mod wallet_health;
pub mod wallet_health_modal;
pub mod workspace;
pub use add_mint_modal::CashuAddMintModal;
pub use create_request_modal::CashuCreateRequestModal;
pub use mint_discovery_modal::CashuMintDiscoveryModal;
pub use nutzap_inbox::{NutzapBadge, NutzapInbox};
pub use nutzap_settings_modal::NutzapSettingsModal;
pub use onchain_modal::CashuOnchainModal;
pub use optimize_modal::CashuOptimizeModal;
pub use pay_request_modal::CashuPayRequestModal;
pub use receive_lightning_modal::CashuReceiveLightningModal;
pub use receive_modal::CashuReceiveModal;
pub use send_lightning_modal::CashuSendLightningModal;
pub use send_modal::CashuSendModal;
pub use setup_wizard::CashuSetupWizard;
pub use token_card::CashuTokenCard;
pub use transfer_modal::CashuTransferModal;
pub use unit_input::{CashuUnitAmountInput, CashuUnitPills};
pub use upgrade_banner::LegacyWalletUpgradeBanner;
pub use wallet_health::WalletHealthIndicator;
pub use wallet_health_modal::WalletHealthModal;
pub use workspace::{CashuPrefillAction, CashuWalletTab, CashuWalletWorkspace};
