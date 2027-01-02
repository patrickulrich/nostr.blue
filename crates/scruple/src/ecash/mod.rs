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
    decode_sip0003_sub_seed_token, derive_send_note_secret, derive_sip0003_sub_seed,
    derive_sip0003_sub_seed_token, encode_sip0003_sub_seed_token, FederationBalance,
    MaxAmountQuote, MeltSubmission, ReceiveOutcome, RecoveryOptions, RecoverySummary,
    RestoreSummary, ScrupleEcashEngine, SendResult, TipActivityContext, DEFAULT_RESTORE_GAP_LIMIT,
    DOMAIN_SEND_SECRET, DOMAIN_SUBSEED, DOMAIN_SUBSEED_TOKEN, SUBSEED_TOKEN_LEN,
    SUBSEED_TOKEN_PREFIX, SUBSEED_TOKEN_VERSION_V1,
};
pub use htlc::{verify_htlc_locktime_margin, HtlcInvoice, MIN_HTLC_LOCKTIME_MARGIN_SECS};
pub use state::{
    CompletedReceiveEntry, EcashNote, EcashNoteState, EcashTxKind, EcashTxRecord, EcashWalletState,
    FederationRecord, HtlcSecretRecord, OutgoingTokenRecord, OutgoingTokenStatus,
    PendingMeltRecord, PendingMintQuoteRecord, PendingReceiveMode, PendingReceiveRecord,
    PendingSendRecord, ScruplePayMerchantConnectorRecord, StoredUnsentTipRecord,
};
pub use token::{
    decode_token_offline, DecodedLock, DecodedScrupleNote, DecodedScrupleToken,
};
pub use url::{
    canonicalize_guardian_url, clean_host_label, is_non_public_ip,
    validate_untrusted_gateway_url, GatewayUrlPolicy,
};
