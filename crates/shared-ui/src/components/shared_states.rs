//! Zero-`Route` shared initializing and sign-in-required screens.
//!
//! Vertical crates pass `Option<NavigationTarget>` (e.g. `Some(route_paths::shop_home().into())`)
//! and open the host-registered `ports::LoginModal`.

use crate::ports::LoginModal;
use crate::stores::ui::i18n::{tr, tr_with_args};
use dioxus::prelude::*;

#[derive(Props, Clone, PartialEq)]
pub struct ApiInitializingStateProps {
    pub item_label: &'static str,
    #[props(default = "⏳")]
    pub icon: &'static str,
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
                h2 { class: "font-semibold text-xl",
                    "{tr_with_args(\"common.preparing\", &[(\"item\", props.item_label)])}"
                }
                p { class: "text-muted-foreground",
                    "{tr_with_args(\"common.initializing_desc\", &[(\"subject\", subject)])}"
                }
            }
        }
    }
}

#[derive(Props, Clone, PartialEq)]
pub struct ApiAuthRequiredStateProps {
    #[props(default = "this page")]
    pub item_label: &'static str,
    #[props(default)]
    pub description: Option<String>,
    #[props(default)]
    pub back_to: Option<NavigationTarget>,
    #[props(default = "Go back".to_string())]
    pub back_label: String,
}

#[component]
pub fn ApiAuthRequiredState(props: ApiAuthRequiredStateProps) -> Element {
    let mut show_login_modal = use_signal(|| false);
    let description = props.description.clone().unwrap_or_else(|| {
        tr_with_args("common.sign_in_to_access", &[("item", props.item_label)])
    });
    let back_label = if props.back_label == "Go back" {
        tr("common.go_back")
    } else {
        props.back_label.clone()
    };
    rsx! {
        div { class: "min-h-[calc(100vh-73px)] flex items-center justify-center p-4",
            div { class: "text-center max-w-md",
                div { class: "w-20 h-20 mx-auto mb-6 rounded-full bg-muted flex items-center justify-center",
                    crate::components::icons::SharedStatesIcon { class: "w-10 h-10 text-muted-foreground".to_string() }
                }
                h2 { class: "font-semibold text-xl mb-2", "{tr(\"common.sign_in_required\")}" }
                p { class: "text-muted-foreground mb-6", "{description}" }
                div { class: "flex flex-col sm:flex-row items-center justify-center gap-3",
                    button {
                        class: "px-4 py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition",
                        onclick: move |_| show_login_modal.set(true),
                        "{tr(\"common.sign_in\")}"
                    }
                    if let Some(back_to) = props.back_to.clone() {
                        Link {
                            to: back_to,
                            class: "px-4 py-2 border border-border rounded-lg hover:bg-muted transition",
                            "{back_label}"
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

const PODCAST_INDEX_AUTH_REASON: &str =
    "nostr.blue uses your signer to authenticate Podcast Index requests over NIP-98.";

pub fn podcast_index_auth_required(
    item_label: &'static str,
    back_to: NavigationTarget,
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
