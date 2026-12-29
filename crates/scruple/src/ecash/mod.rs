//! SIP-0002 Post-Quantum Federated Scruple eCash engine, attestation verifier,
//! offline token inspector, and encrypted multi-federation state.

pub mod attest;
pub mod engine;
pub mod htlc;
mod melt;
mod mint;
mod quorum;
mod restore;
mod select;
pub mod state;
mod swap;
pub mod token;
pub mod url;

pub use engine::{
    derive_send_note_secret, FederationBalance, MaxAmountQuote, MeltSubmission, ReceiveOutcome,
    RecoveryOptions, RecoverySummary, RestoreSummary, ScrupleEcashEngine, SendResult,
    TipActivityContext, DEFAULT_RESTORE_GAP_LIMIT, DOMAIN_SEND_SECRET,
};
pub use htlc::{verify_htlc_locktime_margin, HtlcInvoice, MIN_HTLC_LOCKTIME_MARGIN_SECS};
pub use state::{
    CompletedReceiveEntry, EcashNote, EcashNoteState, EcashTxKind, EcashTxRecord, EcashWalletState,
    FederationRecord, HtlcSecretRecord, OutgoingTokenRecord, OutgoingTokenStatus,
    PendingMeltRecord, PendingMintQuoteRecord, PendingReceiveRecord, PendingSendRecord,
    ScruplePayMerchantConnectorRecord, StoredUnsentTipRecord,
};
pub use token::{
    decode_token_offline, DecodedLock, DecodedScrupleNote, DecodedScrupleToken,
};
pub use url::{
    canonicalize_guardian_url, clean_host_label, is_non_public_ip,
    validate_untrusted_gateway_url, GatewayUrlPolicy,
};
