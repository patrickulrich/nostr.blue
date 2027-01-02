use dioxus::prelude::*;

use super::{Route, Section};

#[component]
pub(super) fn NavLink(
    to: Route,
    icon: Element,
    label: String,
    #[props(default = None)] badge: Option<usize>,
    #[props(default = "bg-blue-600 text-white")] badge_class: &'static str,
) -> Element {
    let current_route = use_route::<Route>();
    // A link is active on its own page. A link to the root of a section is active
    // on every page of that section (Articles on an article); a link to a page
    // inside one is not (Vert videos on a video). Two sections do not work
    // that way: a page over the home feed — a search, a note, a profile — is
    // not the home feed, and the pages that stand alone are not each other.
    let section = to.section();
    let is_active = to == current_route
        || (to.fallback_route().is_none()
            && section == current_route.section()
            && !matches!(section, Section::Home | Section::Standalone));

    let row_class = if is_active {
        "bg-blue-600/12 text-blue-700 dark:text-blue-400 font-semibold"
    } else {
        "text-foreground/85 hover:bg-accent font-medium"
    };
    let icon_class = if is_active {
        "text-blue-700 dark:text-blue-400 shrink-0"
    } else {
        "text-muted-foreground shrink-0"
    };

    rsx! {
        Link {
            to,
            class: "flex items-center justify-start gap-3 px-3 py-2 rounded-xl transition text-[15px] w-full {row_class}",
            span { class: "{icon_class}", {icon} }
            span { class: "truncate", "{label}" }
            if let Some(count) = badge {
                if count > 0 {
                    span { class: "ml-auto min-w-[20px] h-5 px-1.5 rounded-full text-xs font-bold flex items-center justify-center {badge_class}",
                        if count > 99 { "99+" } else { "{count}" }
                    }
                }
            }
        }
    }
}
