//! SIP-0002 Post-Quantum Federated Scruple eCash engine, attestation verifier,
//! offline token inspector, and encrypted multi-federation state.

pub mod attest;
pub mod engine;
pub mod state;
pub mod token;

pub use engine::{
    FederationBalance, MeltSubmission, RecoverySummary, RestoreSummary, ScrupleEcashEngine,
    SendResult,
};
pub use state::{
    EcashNote, EcashNoteState, EcashTxKind, EcashTxRecord, EcashWalletState, FederationRecord,
    PendingMeltRecord, PendingMintQuoteRecord, PendingReceiveRecord, PendingSendRecord,
};
pub use token::{
    compute_note_commitment_and_nullifier, decode_token_offline, verify_note_context_binding,
    DecodedLock, DecodedScrupleNote, DecodedScrupleToken,
};
