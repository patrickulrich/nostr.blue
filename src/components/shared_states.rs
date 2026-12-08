//! The two screens a page shows when it cannot show its content yet: the
//! app is still starting, or the page needs a signed-in user.
//!
//! Every page that gates on a signer shows the same second screen — and it
//! has a way forward: Sign In, and a way back where the page has one.

use crate::components::LoginModal;
use crate::routes::Route;
use dioxus::prelude::*;

#[derive(Props, Clone, PartialEq)]
pub struct ApiInitializingStateProps {
    /// What is being prepared: "podcasts", "trending podcasts".
    pub item_label: &'static str,
    /// The emoji shown while waiting.
    #[props(default = "⏳")]
    pub icon: &'static str,
    /// What the app is initializing, when it is not just "initializing":
    /// " your podcast access".
    #[props(default)]
    pub subject: Option<&'static str>,
}

#[component]
pub fn ApiInitializingState(props: ApiInitializingStateProps) -> Element {
    let subject = props.subject.unwrap_or("");
    rsx! {
        div { class: "min-h-[calc(100vh-73px)] flex items-center justify-center p-4",
            div { class: "text-center max-w-md space-y-4",
                div { class: "w-16 h-16 mx-auto rounded-full bg-muted flex items-center justify-center text-2xl",
                    "{props.icon}"
                }
                h2 { class: "font-semibold text-xl", "Preparing {props.item_label}" }
                p { class: "text-muted-foreground",
                    "nostr.blue is still initializing{subject}. This usually takes a moment after the app starts."
                }
            }
        }
    }
}

#[derive(Props, Clone, PartialEq)]
pub struct ApiAuthRequiredStateProps {
    /// What is behind the sign-in: "podcasts", "your starred repositories".
    /// The standard sentence reads "Sign in with your Nostr identity to
    /// access {item_label}"; a page that gives its own `description` has no
    /// use for it.
    #[props(default = "this page")]
    pub item_label: &'static str,
    /// The sentence under the heading, when the standard one does not say
    /// enough.
    #[props(default)]
    pub description: Option<String>,
    /// A way back, with the words on it.
    #[props(default)]
    pub back_to: Option<Route>,
    #[props(default = "Go back".to_string())]
    pub back_label: String,
}

#[component]
pub fn ApiAuthRequiredState(props: ApiAuthRequiredStateProps) -> Element {
    let mut show_login_modal = use_signal(|| false);
    let description = props.description.clone().unwrap_or_else(|| {
        format!("Sign in with your Nostr identity to access {}.", props.item_label)
    });
    rsx! {
        div { class: "min-h-[calc(100vh-73px)] flex items-center justify-center p-4",
            div { class: "text-center max-w-md",
                div { class: "w-20 h-20 mx-auto mb-6 rounded-full bg-muted flex items-center justify-center",
                    svg {
                        class: "w-10 h-10 text-muted-foreground",
                        xmlns: "http://www.w3.org/2000/svg",
                        width: "24",
                        height: "24",
                        view_box: "0 0 24 24",
                        fill: "none",
                        stroke: "currentColor",
                        stroke_width: "2",
                        stroke_linecap: "round",
                        stroke_linejoin: "round",
                        rect { x: "3", y: "11", width: "18", height: "10", rx: "2" }
                        path { d: "M7 11V7a5 5 0 0 1 10 0v4" }
                    }
                }
                h2 { class: "font-semibold text-xl mb-2", "Sign In Required" }
                p { class: "text-muted-foreground mb-6", "{description}" }
                div { class: "flex flex-col sm:flex-row items-center justify-center gap-3",
                    button {
                        class: "px-4 py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition",
                        onclick: move |_| show_login_modal.set(true),
                        "Sign In"
                    }
                    if let Some(back_to) = props.back_to.clone() {
                        Link {
                            to: back_to,
                            class: "px-4 py-2 border border-border rounded-lg hover:bg-muted transition",
                            "{props.back_label}"
                        }
                    }
                }
            }
        }
        if *show_login_modal.read() {
            LoginModal {
                on_close: move |_| show_login_modal.set(false),
            }
        }
    }
}

/// What the pages that read the Podcast Index need a signer for — the
/// podcast pages, and the RSS albums, artists and tracks shown under Music.
const PODCAST_INDEX_AUTH_REASON: &str =
    "nostr.blue uses your signer to authenticate Podcast Index requests over NIP-98.";

/// The sign-in screen for a page that reads the Podcast Index: the same
/// screen as every other, saying what the signer is for there, and with
/// `back_to` as the way back.
pub fn podcast_index_auth_required(
    item_label: &'static str,
    back_to: Route,
    back_label: &'static str,
) -> Element {
    rsx! {
        ApiAuthRequiredState {
            item_label,
            description: Some(format!(
                "Sign in with your Nostr identity to open this {item_label}. {PODCAST_INDEX_AUTH_REASON}"
            )),
            back_to: Some(back_to),
            back_label: back_label.to_string(),
        }
    }
}

/// The initializing screen for the same pages: it is the podcast index that
/// is being reached.
#[component]
pub fn PodcastIndexInitializingState(item_label: &'static str) -> Element {
    rsx! {
        ApiInitializingState {
            item_label,
            icon: "🎧",
            subject: Some(" your podcast access"),
        }
    }
}
