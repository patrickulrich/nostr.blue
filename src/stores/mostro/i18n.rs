//! Re-export of app-wide i18n (`crate::stores::ui::i18n`) for Mostro P2P modules.
//!
//! Historically Mostro maintained its own locale table; all keys and locale state
//! now live in `crate::stores::ui::i18n`.

pub use crate::stores::ui::i18n::{tr, tr_with_args};
