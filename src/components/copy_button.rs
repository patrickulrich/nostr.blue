//! A button that copies a value to the clipboard and says so.

use crate::components::icons::{CheckIcon, CopyIcon};
use dioxus::prelude::*;

/// How long the button says it has copied, in milliseconds.
const COPIED_FOR_MS: u32 = 2000;

/// A button that copies `value` to the clipboard. Its text is `label`, and
/// `copied_label` for two seconds after a copy; with `icon` it leads with a
/// clipboard that becomes a check.
///
/// The copy goes through `platform::clipboard`, so it works on every
/// platform. A copy that fails changes nothing.
#[component]
pub fn CopyButton(
    value: String,
    #[props(default)]
    label: Option<String>,
    #[props(default)]
    copied_label: Option<String>,
    #[props(default)]
    class: Option<String>,
    /// The classes once it has copied, when they differ.
    #[props(default)]
    copied_class: Option<String>,
    /// What will be copied, for a pointer hovering over the button.
    #[props(default)]
    title: Option<String>,
    #[props(default)]
    icon: bool,
) -> Element {
    let mut copied = use_signal(|| false);
    let label = label.unwrap_or_else(|| "Copy".to_string());
    let copied_label = copied_label.unwrap_or_else(|| "Copied!".to_string());

    rsx! {
        button {
            r#type: "button",
            class: if *copied.read() {
                copied_class.unwrap_or_else(|| {
                    "px-3 py-2 bg-primary text-primary-foreground rounded-lg text-sm shrink-0 transition"
                        .to_string()
                })
            } else {
                class.unwrap_or_else(|| {
                    "px-3 py-2 bg-primary text-primary-foreground rounded-lg text-sm shrink-0 transition"
                        .to_string()
                })
            },
            title: title.unwrap_or_else(|| "Copy to clipboard".to_string()),
            "aria-live": "polite",
            onclick: move |_| {
                let value = value.clone();
                spawn(async move {
                    if crate::platform::clipboard::copy_to_clipboard(&value).await.is_ok() {
                        copied.set(true);
                        crate::platform::timer::sleep_ms(COPIED_FOR_MS).await;
                        copied.set(false);
                    }
                });
            },
            if icon {
                if *copied.read() {
                    CheckIcon { class: "w-3.5 h-3.5 text-green-500 shrink-0".to_string() }
                } else {
                    CopyIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                }
            }
            if *copied.read() {
                "{copied_label}"
            } else {
                "{label}"
            }
        }
    }
}
