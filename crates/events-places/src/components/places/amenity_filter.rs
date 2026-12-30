use crate::services::places::AMENITY_CATEGORIES;
use dioxus::prelude::*;

#[derive(Props, Clone, PartialEq)]
pub struct AmenityFilterProps {
    pub selected: Option<String>,
    pub on_change: EventHandler<Option<String>>,
}

#[component]
pub fn AmenityFilter(props: AmenityFilterProps) -> Element {
    let selected = props.selected.clone();

    rsx! {
        div { class: "flex gap-1.5 overflow-x-auto pb-0.5 scrollbar-hide",
            button {
                r#type: "button",
                class: if selected.is_none() {
                    "px-3 py-1.5 rounded-full text-xs font-semibold whitespace-nowrap bg-blue-500 text-white border border-blue-500 shadow-2xs transition cursor-pointer"
                } else {
                    "px-3 py-1.5 rounded-full text-xs font-medium whitespace-nowrap bg-card text-muted-foreground hover:text-foreground hover:bg-accent border border-border/70 transition cursor-pointer"
                },
                onclick: {
                    let on_change = props.on_change;
                    move |_| on_change.call(None)
                },
                "All"
            }

            for (key, label) in AMENITY_CATEGORIES {
                {
                    let is_active = selected.as_deref() == Some(*key);
                    let key_owned = key.to_string();
                    let on_change = props.on_change;
                    rsx! {
                        button {
                            key: "{key}",
                            r#type: "button",
                            class: if is_active {
                                "px-3 py-1.5 rounded-full text-xs font-semibold whitespace-nowrap bg-blue-500 text-white border border-blue-500 shadow-2xs transition cursor-pointer"
                            } else {
                                "px-3 py-1.5 rounded-full text-xs font-medium whitespace-nowrap bg-card text-muted-foreground hover:text-foreground hover:bg-accent border border-border/70 transition cursor-pointer"
                            },
                            onclick: move |_| {
                                if is_active {
                                    on_change.call(None);
                                } else {
                                    on_change.call(Some(key_owned.clone()));
                                }
                            },
                            "{label}"
                        }
                    }
                }
            }
        }
    }
}
