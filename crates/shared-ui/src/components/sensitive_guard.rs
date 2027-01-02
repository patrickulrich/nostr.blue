//! Content behind a content warning.

use crate::components::SensitiveContent;
use dioxus::prelude::*;

/// Content that may carry a NIP-36 content warning: behind
/// [`SensitiveContent`] when it does — blurred until the reader reveals
/// it — and as it is when it does not. The content is written once.
///
/// The warning is an `Option` inside an `Option` because the component
/// takes children: a caller passes `reason: warning` with its own
/// `Option<String>` (as the other child-bearing components do, see
/// `nip36::get_content_warning`).
#[component]
pub fn SensitiveGuard(
    #[props(default)]
    reason: Option<Option<String>>,
    children: Element,
) -> Element {
    match reason.flatten() {
        Some(reason) => rsx! {
            SensitiveContent { reason, {children} }
        },
        None => rsx! {
            {children}
        },
    }
}
