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
        crate::stores::ui::i18n::tr_with_args("feed.show_new_99_plus", &[("items", plural)])
    } else if count == 1 {
        crate::stores::ui::i18n::tr_with_args("feed.show_new_one", &[("item", singular)])
    } else {
        let count_str = count.to_string();
        crate::stores::ui::i18n::tr_with_args(
            "feed.show_new_many",
            &[("count", count_str.as_str()), ("items", plural)],
        )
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
