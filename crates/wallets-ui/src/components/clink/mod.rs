//! CLINK (*Common Lightning Interface for Nostr Keys*) UI components:
//! - [`ClinkDebitWorkspace`]: spend-only `ndebit1…` wallet management & direct pay
//! - [`AddClinkDebitModal`]: connect an `ndebit1…` debit pointer
//! - [`ClinkBudgetModal`]: request one-time or recurring (`day`/`week`/`month`) budget
//! - [`ClinkOfferPaySheet`]: request & settle `noffer1…` Lightning offers (with QR fallback)
//! - [`ClinkOfferCard`]: compact inline rich-content feed/DM card for `noffer1…`

mod add_debit_modal;
mod budget_modal;
mod offer_card;
mod offer_pay_sheet;
mod workspace;

pub use add_debit_modal::AddClinkDebitModal;
pub use budget_modal::ClinkBudgetModal;
pub use offer_card::ClinkOfferCard;
pub use offer_pay_sheet::ClinkOfferPaySheet;
pub use workspace::{ClinkPrefillAction, ClinkDebitWorkspace};
