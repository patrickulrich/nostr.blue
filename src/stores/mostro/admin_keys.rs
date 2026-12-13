//! Mostro admin/solver key management.
//!
//! Admin keys are used by solvers to take disputes, settle/cancel trades,
//! and chat with both parties. They are distinct from MostroKeys:
//!
//! - Admin keys sign BOTH layers of NIP-59 gift wraps (identity == trade key).
//! - Admin keys don't rotate per-trade.
//! - Admin messages use `Message::new_dispute(...)` with `trade_index: None`.
//!
//! Keys are stored via `platform::storage` (plaintext localStorage on web,
//! native equivalent on desktop/mobile). This matches the pattern used for
//! the Mostro trading mnemonic. For production solvers, consider using a
//! dedicated hardware-backed secret store.

use dioxus::prelude::*;
use nostr::key::Keys;

const ADMIN_NSEC_KEY: &str = "mostro_admin_nsec";

/// Admin/solver key material.
#[derive(Clone, Debug)]
pub struct AdminKeys {
    pub keys: Keys,
}

/// Global reactive state. `None` when no admin keys are loaded.
pub static ADMIN_KEYS: GlobalSignal<Option<AdminKeys>> = Signal::global(|| None);

pub fn try_get() -> Option<AdminKeys> {
    ADMIN_KEYS.read().clone()
}


/// Clear admin keys from storage and state.
pub fn clear() {
    let _ = crate::platform::storage::delete(ADMIN_NSEC_KEY);
    *ADMIN_KEYS.write() = None;
}


