use dioxus::prelude::*;

/// Banner announcing newly arrived items in a feed; clicking refreshes the feed.
#[component]
pub fn NewItemsNotice(
    count: usize,
    singular: &'static str,
    plural: &'static str,
    #[props(default = None)] sticky_top_class: Option<&'static str>,
    on_show: EventHandler<()>,
) -> Element {
    if count == 0 {
        return rsx! {};
    }

    let outer_class = match sticky_top_class {
        Some(top) => format!("sticky {top} z-10 border-b border-border"),
        None => "sticky z-10 border-b border-border".to_string(),
    };

    let label = if count >= 99 {
        format!("Show 99+ new {plural}")
    } else if count == 1 {
        format!("Show 1 new {singular}")
    } else {
        format!("Show {count} new {plural}")
    };

    rsx! {
        div {
            role: "status",
            aria_live: "polite",
            class: "{outer_class}",
            button {
                r#type: "button",
                class: "w-full px-4 py-3 text-center bg-blue-500 hover:bg-blue-600 text-white font-medium transition-colors cursor-pointer",
                onclick: move |_| on_show.call(()),
                "{label}"
            }
        }
    }
}
