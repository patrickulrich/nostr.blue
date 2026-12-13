use dioxus::prelude::*;

use super::{Route, Section};

#[component]
pub(super) fn NavLink(
    to: Route,
    icon: Element,
    label: &'static str,
    #[props(default = None)] badge: Option<usize>,
) -> Element {
    let current_route = use_route::<Route>();
    // A link is bold on its own page. A link to the root of a section is bold
    // on every page of that section (Articles on an article); a link to a page
    // inside one is not (Vert videos on a video). Two sections do not work
    // that way: a page over the home feed — a search, a note, a profile — is
    // not the home feed, and the pages that stand alone are not each other.
    let section = to.section();
    let is_active = to == current_route
        || (to.fallback_route().is_none()
            && section == current_route.section()
            && !matches!(section, Section::Home | Section::Standalone));

    let font_class = if is_active { "font-bold" } else { "" };
    rsx! {
        Link {
            to,
            class: "flex items-center justify-start gap-4 px-4 py-2 rounded-full hover:bg-accent transition text-xl w-full {font_class}",
            {icon}
            span { "{label}" }
            if let Some(count) = badge {
                if count > 0 {
                    span { class: "ml-auto min-w-[24px] h-6 px-2 bg-primary text-primary-foreground rounded-full text-sm font-bold flex items-center justify-center",
                        "{count}"
                    }
                }
            }
        }
    }
}
