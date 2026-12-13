//! The mint a wallet dialog acts on.

use crate::stores::cashu;
use dioxus::prelude::*;

/// The mint a wallet dialog starts on — the first of the wallet's mints —
/// kept valid as the list changes: when the selection is empty or no
/// longer one of the wallet's mints, the first mint is selected, or
/// nothing when the wallet has none.
pub fn use_selected_mint() -> Signal<String> {
    let mut selected_mint = use_signal(|| cashu::get_mints().first().cloned().unwrap_or_default());
    use_effect(move || {
        let current_mints = cashu::get_mints();
        let current_selection = selected_mint.read().clone();
        if current_selection.is_empty() {
            if let Some(first_mint) = current_mints.first() {
                selected_mint.set(first_mint.clone());
            }
        } else if !current_mints.contains(&current_selection) {
            if let Some(first_mint) = current_mints.first() {
                selected_mint.set(first_mint.clone());
            } else {
                selected_mint.set(String::new());
            }
        }
    });
    selected_mint
}
