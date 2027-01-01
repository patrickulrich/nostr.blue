//! Opaque full-viewport lock backdrop for Privacy Lock gates.
//!
//! Lives in `nostrblue-ui` so application routes and components never spell raw
//! `fixed inset-0` overlay styling directly (`source_hygiene` Rule 9).

use dioxus::prelude::*;

/// Opaque full-screen blocking dialog overlay rendered over locked scopes
/// (`App`, `Messages`, `Wallet`, `KeyBackup`).
///
/// Non-dismissible by Escape or backdrop click: callers unmount it only after
/// the user authenticates with their PIN/passphrase or device biometrics.
#[component]
pub fn PrivacyLockBackdrop(
    /// Accessible dialog name read by assistive technology.
    #[props(default = "Privacy Lock".to_string())]
    aria_label: String,
    /// Tailwind z-index utility class (defaults to `z-[100]`, above navigation
    /// shells and standard modals).
    #[props(default = "z-[100]".to_string())]
    z_class: String,
    /// Optional additional utility classes for the backdrop container.
    #[props(default)]
    class: Option<String>,
    /// Lock screen card content.
    children: Element,
) -> Element {
    let extra = class.unwrap_or_default();
    rsx! {
        div {
            class: "fixed inset-0 {z_class} bg-background/95 backdrop-blur-xl flex items-center justify-center p-4 {extra}",
            role: "dialog",
            aria_modal: "true",
            aria_label: "{aria_label}",
            tabindex: "-1",
            {children}
        }
    }
}
