//! Mostro P2P exchange client (GiftWrap transport)
//!
//! This module wraps the `mostro-core` helpers for sending and receiving
//! trade messages over NIP-59 GiftWraps.
//!
//! Critical: do NOT use `client.unwrap_gift_wrap()` for Mostro messages.
//! Mostro uses an asymmetric wrap (identity key signs the seal, trade key
//! authors the rumor), which trips `nostr-sdk`'s `SenderMismatch` check.
//! Always use [`unwrap_mostro_response`].
//!
//! Reference: mostro-core `nip59::wrap_message` and `nip59::unwrap_message`.
//!
//! Sender authentication (S2): the daemon signs every seal with ONE
//! keypair, so an inbound envelope is the daemon's only when its seal
//! signer and rumor author both equal the configured daemon pubkey. Open
//! envelopes with [`unwrap_mostro_response_from`] (or its config-resolved
//! wrapper [`unwrap_mostro_response`]) and apply actions through
//! [`apply_mostro_action_from`]; each refuses anything else before trade
//! state is touched. Without a configured daemon both fail closed.

mod actions;
mod disputes;
mod messages;
mod orders;
#[cfg(test)]
mod tests;

pub use actions::*;
pub use disputes::*;
pub use messages::*;
pub use orders::*;
