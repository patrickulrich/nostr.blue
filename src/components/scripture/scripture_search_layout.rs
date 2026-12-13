//! A scripture search page's frame: the box, what it says about what is
//! searched, and the results — or the reason there are none.

use crate::components::icons::{ArrowLeftIcon, SearchIcon};
use crate::routes::Route;
use dioxus::html::input_data::keyboard_types::Key;
use dioxus::prelude::*;

/// The frame of a search page. `query` is what the box holds and
/// `on_search` looks for it; `children` are the results once a search has
/// been made that found some, and `empty` says why not when it found none.
#[component]
pub fn ScriptureSearchLayout(
    title: String,
    back_to: Route,
    placeholder: String,
    query: Signal<String>,
    on_search: EventHandler<()>,
    /// The line under the box: what is being searched.
    hint: Element,
    has_searched: bool,
    result_count: usize,
    empty: Element,
    children: Element,
) -> Element {
    rsx! {
        div { class: "max-w-3xl mx-auto p-4 space-y-6",
            div { class: "flex items-center gap-4",
                Link {
                    to: back_to,
                    class: "p-2 hover:bg-muted rounded-lg transition",
                    aria_label: "Back",
                    ArrowLeftIcon { class: "w-5 h-5".to_string() }
                }
                h1 { class: "text-2xl font-bold", "{title}" }
            }
            div { class: "relative",
                input {
                    r#type: "text",
                    placeholder: "{placeholder}",
                    class: "w-full px-4 py-3 pr-12 border border-border rounded-full bg-card text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                    value: "{query}",
                    oninput: move |evt| query.set(evt.value()),
                    onkeydown: move |evt| {
                        if evt.key() == Key::Enter {
                            on_search.call(());
                        }
                    },
                }
                button {
                    class: "absolute right-2 top-1/2 -translate-y-1/2 p-2 hover:bg-muted rounded-full transition",
                    aria_label: "Search",
                    onclick: move |_| on_search.call(()),
                    SearchIcon { class: "w-5 h-5 text-muted-foreground".to_string() }
                }
            }
            div { class: "text-sm text-muted-foreground", {hint} }
            if has_searched {
                if result_count == 0 {
                    {empty}
                } else {
                    p { class: "text-sm text-muted-foreground", "{result_count} results" }
                    div { class: "space-y-3", {children} }
                }
            }
        }
    }
}
