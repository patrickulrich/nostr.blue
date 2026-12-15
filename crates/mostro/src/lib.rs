//! Headless Mostro P2P protocol v2 engine for nostr.blue (`mostro-core 0.17.5`).
//!
//! Isolates pure wire-format parsing, kind-14 + legacy kind-1059 chat crypto,
//! ChaCha20-Poly1305 attachment encryption, and NIP-33 `source` tag routing
//! with zero Dioxus UI dependencies.

pub mod chat;
pub mod encrypted_attachment;
pub mod helpers;
pub mod nip69;
pub mod source_tag;
