//! The page a viewer is: the bar along the top, and under it the thing
//! viewed — or, until it is there, the spinner; or, when it could not be
//! fetched, what went wrong and the way back.

use crate::components::icons::{
    AlertTriangleIcon, ArrowLeftIcon, RefreshIcon, SearchIcon, SpinnerIcon,
};
use crate::components::{ClientInitializing, PanelErrorBoundary, PublishQueueIndicator};
use crate::stores::nostr_client;
use dioxus::prelude::*;

/// The bar along the top of a viewer, which stays while the page
/// scrolls: the way back, and the page's title.
#[derive(Props, Clone, PartialEq)]
pub struct ViewerHeaderProps {
    /// Where the way back leads; `None` goes back in history instead.
    #[props(default)]
    pub back_to: Option<NavigationTarget>,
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
        div { class: "sticky top-0 {props.z_index} bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
            div { class: "min-h-[52px] px-3 sm:px-4 py-2 flex items-center gap-3",
                if let Some(back_to) = props.back_to.clone() {
                    Link {
                        to: back_to,
                        class: "inline-flex items-center gap-1.5 px-2 py-1.5 -ml-1.5 rounded-full text-sm font-medium text-muted-foreground hover:text-foreground hover:bg-accent transition shrink-0",
                        aria_label: if props.back_label.is_empty() { Some("Go back") } else { None },
                        ArrowLeftIcon { class: "w-5 h-5".to_string() }
                        if !props.back_label.is_empty() {
                            span { class: "hidden sm:inline", "{props.back_label}" }
                        }
                    }
                } else {
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-2 py-1.5 -ml-1.5 rounded-full text-sm font-medium text-muted-foreground hover:text-foreground hover:bg-accent transition shrink-0 cursor-pointer",
                        aria_label: if props.back_label.is_empty() { Some("Go back") } else { None },
                        onclick: move |_| nav.go_back(),
                        ArrowLeftIcon { class: "w-5 h-5".to_string() }
                        if !props.back_label.is_empty() {
                            span { class: "hidden sm:inline", "{props.back_label}" }
                        }
                    }
                }
                if has_title_row || props.subtitle.is_some() {
                    div { class: "flex-1 min-w-0",
                        if has_title_row {
                            div { class: "flex items-center gap-2 min-w-0",
                                if !props.title.is_empty() {
                                    h1 {
                                        class: if has_title_icon { "text-base sm:text-lg font-bold tracking-tight flex items-center gap-2 truncate" } else { "text-base sm:text-lg font-bold tracking-tight truncate" },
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
                div { class: "ml-auto flex items-center gap-1.5 shrink-0",
                    if let Some(actions) = props.actions {
                        {actions}
                    }
                    div { class: "lg:hidden shrink-0",
                        PublishQueueIndicator {}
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
        div { class: "flex items-center justify-center py-16 px-4",
            div { class: "flex flex-col items-center gap-3 text-muted-foreground",
                div { class: "w-12 h-12 rounded-full nb-orb-surface flex items-center justify-center text-primary",
                    SpinnerIcon { class: "w-6 h-6 animate-spin".to_string() }
                }
                span { class: "text-sm font-medium", "Loading {what}..." }
            }
        }
    }
}

/// What a viewer shows when what it views could not be fetched.
#[component]
pub fn ViewerError(
    message: String,
    #[props(default)] back_to: Option<NavigationTarget>,
    back_label: String,
    #[props(default)] on_retry: Option<Callback<()>>,
) -> Element {
    let nav = use_navigator();
    rsx! {
        div { class: "text-center py-14 px-4 max-w-md mx-auto space-y-4",
            div { class: "w-14 h-14 mx-auto rounded-full nb-orb-surface flex items-center justify-center text-destructive",
                AlertTriangleIcon { class: "w-7 h-7".to_string() }
            }
            h3 { class: "text-xl font-bold tracking-tight text-foreground", "Couldn't load content" }
            p { class: "text-sm text-muted-foreground", "{message}" }
            div { class: "flex items-center justify-center gap-2.5 pt-1 flex-wrap",
                if let Some(retry) = on_retry {
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-5 py-2 bg-primary text-primary-foreground rounded-full text-sm font-semibold hover:bg-primary/90 transition cursor-pointer",
                        onclick: move |_| retry.call(()),
                        RefreshIcon { class: "w-4 h-4".to_string() }
                        "Try Again"
                    }
                }
                if let Some(route) = back_to {
                    Link {
                        to: route,
                        class: if on_retry.is_some() {
                            "inline-flex items-center gap-1.5 px-5 py-2 border border-border rounded-full text-sm font-medium hover:bg-accent transition"
                        } else {
                            "inline-flex items-center gap-1.5 px-5 py-2 bg-primary text-primary-foreground rounded-full text-sm font-semibold hover:bg-primary/90 transition"
                        },
                        ArrowLeftIcon { class: "w-4 h-4".to_string() }
                        if back_label.is_empty() { "Go Back" } else { "{back_label}" }
                    }
                } else {
                    button {
                        r#type: "button",
                        class: if on_retry.is_some() {
                            "inline-flex items-center gap-1.5 px-5 py-2 border border-border rounded-full text-sm font-medium hover:bg-accent transition cursor-pointer"
                        } else {
                            "inline-flex items-center gap-1.5 px-5 py-2 bg-primary text-primary-foreground rounded-full text-sm font-semibold hover:bg-primary/90 transition cursor-pointer"
                        },
                        onclick: move |_| nav.go_back(),
                        ArrowLeftIcon { class: "w-4 h-4".to_string() }
                        if back_label.is_empty() { "Go Back" } else { "{back_label}" }
                    }
                }
            }
        }
    }
}

fn capitalized(what: &str) -> String {
    let mut chars = what.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// What a viewer shows when there is nothing at the address it was sent to.
#[component]
pub fn ViewerNotFound(
    what: String,
    #[allow(unused_variables)]
    picture: String,
    #[props(default)] back_to: Option<NavigationTarget>,
    back_label: String,
) -> Element {
    let nav = use_navigator();
    rsx! {
        div { class: "text-center py-14 px-4 max-w-md mx-auto space-y-4",
            div { class: "w-14 h-14 mx-auto rounded-full nb-orb-surface flex items-center justify-center text-muted-foreground",
                SearchIcon { class: "w-7 h-7".to_string() }
            }
            h3 { class: "text-xl font-bold tracking-tight text-foreground", "{what} not found" }
            if let Some(route) = back_to {
                Link {
                    to: route,
                    class: "inline-flex items-center gap-1.5 px-5 py-2 bg-primary text-primary-foreground rounded-full text-sm font-semibold hover:bg-primary/90 transition",
                    ArrowLeftIcon { class: "w-4 h-4".to_string() }
                    if back_label.is_empty() { "Go Back" } else { "{back_label}" }
                }
            } else {
                button {
                    r#type: "button",
                    class: "inline-flex items-center gap-1.5 px-5 py-2 bg-primary text-primary-foreground rounded-full text-sm font-semibold hover:bg-primary/90 transition cursor-pointer",
                    onclick: move |_| nav.go_back(),
                    ArrowLeftIcon { class: "w-4 h-4".to_string() }
                    if back_label.is_empty() { "Go Back" } else { "{back_label}" }
                }
            }
        }
    }
}

#[derive(Props, Clone, PartialEq)]
pub struct ViewerShellProps {
    #[props(default)]
    pub back_to: Option<NavigationTarget>,
    #[props(default)]
    pub back_label: String,
    #[props(default)]
    pub title: String,
    #[props(default)]
    pub title_icon: Option<Element>,
    #[props(default)]
    pub title_badge: Option<Element>,
    #[props(default)]
    pub subtitle: Option<Element>,
    #[props(default)]
    pub actions: Option<Element>,
    #[props(default = "z-20")]
    pub z_index: &'static str,
    #[props(default = "max-w-2xl")]
    pub max_width: &'static str,
    pub what: String,
    #[props(default)]
    pub not_found_picture: String,
    #[props(default)]
    pub loading_skeleton: Option<Element>,
    #[props(default)]
    pub on_retry: Option<Callback<()>>,
    pub loading: ReadSignal<bool>,
    pub error: ReadSignal<Option<String>>,
    pub content: Option<Element>,
}

#[component]
pub fn ViewerShell(props: ViewerShellProps) -> Element {
    let loading = *props.loading.read();
    let error = props.error.read().clone();
    rsx! {
        div { class: "min-h-screen",
            ViewerHeader {
                back_to: props.back_to.clone(),
                back_label: props.back_label.clone(),
                title: props.title.clone(),
                title_icon: props.title_icon,
                title_badge: props.title_badge,
                subtitle: props.subtitle,
                actions: props.actions,
                z_index: props.z_index,
            }
            div { class: "{props.max_width} mx-auto",
                if !*nostr_client::CLIENT_INITIALIZED.read() {
                    ClientInitializing {}
                } else if loading {
                    if let Some(skeleton) = props.loading_skeleton {
                        {skeleton}
                    } else {
                        ViewerLoading { what: props.what.clone() }
                    }
                } else if let Some(message) = error.as_ref() {
                    ViewerError {
                        message: message.clone(),
                        back_to: props.back_to.clone(),
                        back_label: props.back_label.clone(),
                        on_retry: props.on_retry,
                    }
                } else if let Some(content) = props.content {
                    PanelErrorBoundary { label: "content",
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

    #[test]
    fn what_is_named_in_lower_case_and_capitalized() {
        assert_eq!(capitalized("chess game"), "Chess game");
        assert_eq!(capitalized("poll"), "Poll");
        assert_eq!(capitalized(""), "");
    }
}
