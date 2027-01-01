//! Who a zap is from, as far as anyone but the recipient can tell.

use crate::utils::nips::dip03::ZapVisibility;
use dioxus::prelude::*;

fn visibility_label(mode: ZapVisibility) -> &'static str {
    match mode {
        ZapVisibility::Public => "Public",
        ZapVisibility::Anonymous => "Anonymous",
        ZapVisibility::Private => "Private",
        ZapVisibility::NonZap => "Non-Zap",
    }
}

/// What the chosen visibility means for the zap about to be sent.
fn visibility_meaning(mode: ZapVisibility, recipient: Option<&str>) -> String {
    match mode {
        ZapVisibility::Public => "Everyone can see your identity and message".to_string(),
        ZapVisibility::Anonymous => "Your identity is hidden from everyone".to_string(),
        ZapVisibility::Private => match recipient {
            Some(recipient) => format!("Only {recipient} can see your identity and message"),
            None => "Only the recipient can see your identity and message".to_string(),
        },
        ZapVisibility::NonZap => {
            "Plain Lightning payment with no public or private Nostr receipt (best for DM tips)"
                .to_string()
        }
    }
}

/// The four visibilities a zap can have, one button each, and a line saying
/// what the chosen one means. `recipient` names who a private zap is for
/// ("Alby", "the artist").
#[component]
pub fn ZapVisibilitySelector(
    visibility: Signal<ZapVisibility>,
    #[props(default)]
    recipient: Option<String>,
) -> Element {
    rsx! {
        div { class: "space-y-1.5",
            label { class: "block text-sm font-medium", "Visibility" }
            div { class: "grid grid-cols-2 sm:grid-cols-4 gap-2",
                for (mode, name) in [
                    (ZapVisibility::Public, visibility_label(ZapVisibility::Public)),
                    (ZapVisibility::Anonymous, visibility_label(ZapVisibility::Anonymous)),
                    (ZapVisibility::Private, visibility_label(ZapVisibility::Private)),
                    (ZapVisibility::NonZap, visibility_label(ZapVisibility::NonZap)),
                ] {
                    button {
                        key: "{name}",
                        r#type: "button",
                        class: if *visibility.read() == mode {
                            "px-3 py-1.5 rounded bg-primary text-primary-foreground text-sm font-medium"
                        } else {
                            "px-3 py-1.5 rounded bg-secondary text-secondary-foreground hover:bg-secondary/80 text-sm"
                        },
                        onclick: move |_| visibility.set(mode),
                        "{name}"
                    }
                }
            }
            p { class: "text-xs text-muted-foreground",
                "{visibility_meaning(*visibility.read(), recipient.as_deref())}"
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A private zap's meaning names the one it is for when the caller knows.
    #[test]
    fn a_private_zap_says_who_sees_it() {
        assert_eq!(
            visibility_meaning(ZapVisibility::Private, Some("Alby")),
            "Only Alby can see your identity and message"
        );
        assert_eq!(
            visibility_meaning(ZapVisibility::Private, None),
            "Only the recipient can see your identity and message"
        );
        assert_eq!(
            visibility_meaning(ZapVisibility::Public, Some("Alby")),
            "Everyone can see your identity and message"
        );
    }

    #[test]
    fn non_zap_label_and_meaning_describe_plain_lightning() {
        assert_eq!(visibility_label(ZapVisibility::Public), "Public");
        assert_eq!(visibility_label(ZapVisibility::Anonymous), "Anonymous");
        assert_eq!(visibility_label(ZapVisibility::Private), "Private");
        assert_eq!(visibility_label(ZapVisibility::NonZap), "Non-Zap");
        assert_eq!(
            visibility_meaning(ZapVisibility::NonZap, Some("Alice")),
            "Plain Lightning payment with no public or private Nostr receipt (best for DM tips)"
        );
        assert_eq!(
            visibility_meaning(ZapVisibility::NonZap, None),
            "Plain Lightning payment with no public or private Nostr receipt (best for DM tips)"
        );
    }
}
