//! The page a viewer is: the bar along the top, and under it the thing
//! viewed — or, until it is there, the spinner; or, when it could not be
//! fetched, what went wrong and the way back.

use crate::components::ClientInitializing;
use crate::routes::Route;
use crate::stores::nostr_client;
use dioxus::prelude::*;

/// The bar along the top of a viewer, which stays while the page
/// scrolls: the way back, and the page's title.
#[derive(Props, Clone, PartialEq)]
pub struct ViewerHeaderProps {
    /// Where the way back leads; `None` goes back in history instead.
    pub back_to: Option<Route>,
    /// What the way back says; the chevron alone when it is empty.
    #[props(default)]
    pub back_label: String,
    /// The page's title; none when it is empty.
    #[props(default)]
    pub title: String,
    /// A picture before the title.
    #[props(default)]
    pub title_icon: Option<Element>,
    /// Optional inline badge placed immediately after the title.
    #[props(default)]
    pub title_badge: Option<Element>,
    /// Optional subtitle shown beneath the title.
    #[props(default)]
    pub subtitle: Option<Element>,
    /// Optional right-aligned actions cluster (share, zap, edit, overflow menu, cart, etc.).
    #[props(default)]
    pub actions: Option<Element>,
    /// Sticky stacking class (defaults to `"z-20"`).
    #[props(default = "z-20")]
    pub z_index: &'static str,
}

#[component]
pub fn ViewerHeader(props: ViewerHeaderProps) -> Element {
    let nav = use_navigator();
    let has_title_icon = props.title_icon.is_some();
    let has_title_row = !props.title.is_empty() || props.title_badge.is_some();
    rsx! {
        div { class: "sticky top-0 {props.z_index} bg-background/80 backdrop-blur-sm border-b border-border",
            div { class: "px-4 py-3 flex items-center gap-4",
                if let Some(back_to) = props.back_to.clone() {
                    Link {
                        to: back_to,
                        class: "flex items-center gap-2 text-muted-foreground hover:text-foreground transition shrink-0",
                        aria_label: if props.back_label.is_empty() { Some("Go back") } else { None },
                        crate::components::icons::ChevronLeftAlt3Icon { class: "w-5 h-5".to_string() }
                        if !props.back_label.is_empty() {
                            "{props.back_label}"
                        }
                    }
                } else {
                    button {
                        r#type: "button",
                        class: "flex items-center gap-2 text-muted-foreground hover:text-foreground transition shrink-0",
                        aria_label: if props.back_label.is_empty() { Some("Go back") } else { None },
                        onclick: move |_| nav.go_back(),
                        crate::components::icons::ChevronLeftAlt3Icon { class: "w-5 h-5".to_string() }
                        if !props.back_label.is_empty() {
                            "{props.back_label}"
                        }
                    }
                }
                if has_title_row || props.subtitle.is_some() {
                    div { class: "flex-1 min-w-0",
                        if has_title_row {
                            div { class: "flex items-center gap-2 min-w-0",
                                if !props.title.is_empty() {
                                    h1 {
                                        class: if has_title_icon { "text-xl font-bold flex items-center gap-2 truncate" } else { "text-xl font-bold truncate" },
                                        {props.title_icon}
                                        "{props.title}"
                                    }
                                }
                                if let Some(badge) = props.title_badge {
                                    {badge}
                                }
                            }
                        }
                        if let Some(subtitle) = props.subtitle {
                            {subtitle}
                        }
                    }
                }
                if let Some(actions) = props.actions {
                    div { class: "ml-auto flex items-center gap-2 shrink-0",
                        {actions}
                    }
                }
            }
        }
    }
}

/// The spinner a viewer shows while what it views is on its way.
#[component]
pub fn ViewerLoading(what: String) -> Element {
    rsx! {
        div { class: "flex items-center justify-center py-12",
            div { class: "flex flex-col items-center gap-3 text-muted-foreground",
                span { class: "inline-block w-8 h-8 border-4 border-current border-t-transparent rounded-full animate-spin" }
                "Loading {what}..."
            }
        }
    }
}

/// What a viewer shows when what it views could not be fetched.
#[component]
pub fn ViewerError(message: String, back_to: Route, back_label: String) -> Element {
    rsx! {
        div { class: "text-center py-12 px-4",
            div { class: "text-6xl mb-4", "\u{26A0}\u{FE0F}" }
            h3 { class: "text-xl font-semibold mb-2", "Error" }
            p { class: "text-muted-foreground mb-4", "{message}" }
            Link {
                to: back_to,
                class: "inline-block px-6 py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition",
                "{back_label}"
            }
        }
    }
}

/// `what` as it starts a sentence: "Loading chess game..." is followed
/// by "Chess game not found".
fn capitalized(what: &str) -> String {
    let mut chars = what.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// What a viewer shows when there is nothing at the address it was sent
/// to.
#[component]
pub fn ViewerNotFound(what: String, picture: String, back_to: Route, back_label: String) -> Element {
    rsx! {
        div { class: "text-center py-12 px-4",
            div { class: "text-6xl mb-4", "{picture}" }
            h3 { class: "text-xl font-semibold mb-2", "{what} not found" }
            Link {
                to: back_to,
                class: "inline-block mt-4 px-6 py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition",
                "{back_label}"
            }
        }
    }
}

/// A viewer page. The bar along the top; under it, once the client is
/// ready, what the page views — or, in its place, the spinner while it is
/// on its way, the error when it could not be fetched, and a line saying
/// it was not found when the relays returned nothing.
#[derive(Props, Clone, PartialEq)]
pub struct ViewerShellProps {
    /// Where the way back leads.
    pub back_to: Route,
    /// What the way back says; the chevron alone when it is empty.
    #[props(default)]
    pub back_label: String,
    /// The page's title; none when it is empty.
    #[props(default)]
    pub title: String,
    /// A picture before the title.
    #[props(default)]
    pub title_icon: Option<Element>,
    /// Optional subtitle shown beneath the title.
    #[props(default)]
    pub subtitle: Option<Element>,
    /// Optional right-aligned header actions.
    #[props(default)]
    pub actions: Option<Element>,
    /// Tailwind max-width utility class for the content container.
    #[props(default = "max-w-2xl")]
    pub max_width: &'static str,
    /// What the page views, named in "Loading {what}..." and
    /// "{What} not found".
    pub what: String,
    /// The picture above "{What} not found".
    #[props(default = "\u{2753}".to_string())]
    pub not_found_picture: String,
    /// Whether what the page views is still on its way.
    pub loading: ReadSignal<bool>,
    /// Why what the page views could not be fetched.
    pub error: ReadSignal<Option<String>>,
    /// What the page views, once it is there.
    pub content: Option<Element>,
}

#[component]
pub fn ViewerShell(props: ViewerShellProps) -> Element {
    let loading = *props.loading.read();
    let error = props.error.read().clone();
    rsx! {
        div { class: "min-h-screen",
            ViewerHeader {
                back_to: Some(props.back_to.clone()),
                back_label: props.back_label.clone(),
                title: props.title.clone(),
                title_icon: props.title_icon,
                subtitle: props.subtitle,
                actions: props.actions,
            }
            div { class: "{props.max_width} mx-auto",
                if !*nostr_client::CLIENT_INITIALIZED.read() {
                    ClientInitializing {}
                } else if loading {
                    ViewerLoading { what: props.what.clone() }
                } else if let Some(message) = error.as_ref() {
                    ViewerError {
                        message: message.clone(),
                        back_to: props.back_to.clone(),
                        back_label: props.back_label.clone(),
                    }
                } else if let Some(content) = props.content {
                    crate::components::PanelErrorBoundary { label: "content",
                        {content}
                    }
                } else {
                    ViewerNotFound {
                        what: capitalized(&props.what),
                        picture: props.not_found_picture.clone(),
                        back_to: props.back_to.clone(),
                        back_label: props.back_label.clone(),
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The loading line names what is loaded in lower case; the line
    /// that says it was not found starts with a capital.
    #[test]
    fn what_is_named_in_lower_case_and_capitalized() {
        assert_eq!(capitalized("chess game"), "Chess game");
        assert_eq!(capitalized("poll"), "Poll");
        assert_eq!(capitalized(""), "");
    }
}
