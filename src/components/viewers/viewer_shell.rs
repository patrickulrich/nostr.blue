//! Root `Route`-typed wrapper over `nostrblue_shared_ui::components::viewer_shell`.

use crate::routes::Route;
use dioxus::prelude::*;
#[allow(unused_imports)]
pub use nostrblue_shared_ui::components::viewer_shell::ViewerLoading;

fn route_to_target(route: Option<Route>) -> Option<NavigationTarget> {
    route.map(|r| NavigationTarget::Internal(r.to_string()))
}

#[derive(Props, Clone, PartialEq)]
pub struct ViewerHeaderProps {
    pub back_to: Option<Route>,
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
}

#[component]
pub fn ViewerHeader(props: ViewerHeaderProps) -> Element {
    rsx! {
        nostrblue_shared_ui::components::viewer_shell::ViewerHeader {
            back_to: route_to_target(props.back_to),
            back_label: props.back_label,
            title: props.title,
            title_icon: props.title_icon,
            title_badge: props.title_badge,
            subtitle: props.subtitle,
            actions: props.actions,
            z_index: props.z_index,
        }
    }
}

#[component]
pub fn ViewerError(
    message: String,
    #[props(into)] back_to: Option<Route>,
    back_label: String,
    #[props(default)] on_retry: Option<Callback<()>>,
) -> Element {
    rsx! {
        nostrblue_shared_ui::components::viewer_shell::ViewerError {
            message,
            back_to: route_to_target(back_to),
            back_label,
            on_retry,
        }
    }
}

#[component]
pub fn ViewerNotFound(
    what: String,
    picture: String,
    #[props(into)] back_to: Option<Route>,
    back_label: String,
) -> Element {
    rsx! {
        nostrblue_shared_ui::components::viewer_shell::ViewerNotFound {
            what,
            picture,
            back_to: route_to_target(back_to),
            back_label,
        }
    }
}

#[derive(Props, Clone, PartialEq)]
pub struct ViewerShellProps {
    #[props(into, default)]
    pub back_to: Option<Route>,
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
    rsx! {
        nostrblue_shared_ui::components::viewer_shell::ViewerShell {
            back_to: route_to_target(props.back_to),
            back_label: props.back_label,
            title: props.title,
            title_icon: props.title_icon,
            title_badge: props.title_badge,
            subtitle: props.subtitle,
            actions: props.actions,
            z_index: props.z_index,
            max_width: props.max_width,
            what: props.what,
            not_found_picture: props.not_found_picture,
            loading_skeleton: props.loading_skeleton,
            on_retry: props.on_retry,
            loading: props.loading,
            error: props.error,
            content: props.content,
        }
    }
}
