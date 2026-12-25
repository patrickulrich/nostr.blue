//! SIP-0002 Post-Quantum Federated Scruple eCash engine, attestation verifier,
//! offline token inspector, and encrypted multi-federation state.

pub mod attest;
pub mod engine;
pub mod state;
pub mod token;
pub mod url;

pub use engine::{
    FederationBalance, MaxAmountQuote, MeltSubmission, RecoverySummary, RestoreSummary,
    ScrupleEcashEngine, SendResult, DEFAULT_RESTORE_GAP_LIMIT,
};
pub use state::{
    CompletedReceiveEntry, EcashNote, EcashNoteState, EcashTxKind, EcashTxRecord, EcashWalletState,
    FederationRecord, OutgoingTokenRecord, OutgoingTokenStatus, PendingMeltRecord,
    PendingMintQuoteRecord, PendingReceiveRecord, PendingSendRecord,
};
pub use token::{
    decode_token_offline, DecodedLock, DecodedScrupleNote, DecodedScrupleToken,
};
pub use url::{
    canonicalize_guardian_url, clean_host_label, is_non_public_ip,
    validate_untrusted_gateway_url, GatewayUrlPolicy,
};
