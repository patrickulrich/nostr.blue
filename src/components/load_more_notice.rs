use dioxus::prelude::*;

/// Retry banner shown when loading a later page of a paginated feed fails.
#[component]
pub fn LoadMoreNotice(on_retry: EventHandler<()>) -> Element {
    rsx! {
        div { role: "alert", class: "p-4 text-center",
            button {
                r#type: "button",
                class: "text-sm text-muted-foreground hover:text-foreground underline transition",
                onclick: move |_| on_retry.call(()),
                "{crate::stores::ui::i18n::tr(\"feed.load_more_error\")}"
            }
        }
    }
}
