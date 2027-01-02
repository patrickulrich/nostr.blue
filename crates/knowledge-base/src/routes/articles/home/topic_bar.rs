use crate::components::icons::SparklesIcon;
use dioxus::prelude::*;

/// Horizontal scrollable topic ribbon pinning the user's NIP-51 `10015` interests
/// first, followed by top frequency-ranked hashtags from loaded essays.
#[component]
pub fn ArticlesTopicBar(
    topics: Vec<(String, bool)>,
    selected_topic: Option<String>,
    on_select_topic: EventHandler<Option<String>>,
) -> Element {
    if topics.is_empty() && selected_topic.is_none() {
        return rsx! {};
    }

    rsx! {
        div { class: "border-b border-border/60 bg-background/60",
            div { class: "max-w-[1280px] mx-auto px-4 sm:px-6 lg:px-8 py-2.5 flex items-center gap-2 overflow-x-auto scrollbar-hide",
                button {
                    r#type: "button",
                    class: if selected_topic.is_none() {
                        "px-3 py-1 rounded-full text-xs font-semibold bg-foreground text-background whitespace-nowrap transition cursor-pointer shrink-0"
                    } else {
                        "px-3 py-1 rounded-full text-xs font-medium bg-muted/70 text-muted-foreground hover:text-foreground hover:bg-accent whitespace-nowrap transition cursor-pointer shrink-0"
                    },
                    onclick: move |_| on_select_topic.call(None),
                    "All Topics"
                }
                for (tag, is_interest) in topics {
                    {
                        let is_active = selected_topic
                            .as_deref()
                            .is_some_and(|s| s.eq_ignore_ascii_case(&tag));
                        let tag_click = tag.clone();
                        rsx! {
                            button {
                                key: "topic-{tag}",
                                r#type: "button",
                                class: if is_active {
                                    "px-3 py-1 rounded-full text-xs font-semibold bg-blue-500 text-white whitespace-nowrap transition cursor-pointer shrink-0 inline-flex items-center gap-1"
                                } else if is_interest {
                                    "px-3 py-1 rounded-full text-xs font-medium bg-blue-500/10 text-blue-600 dark:text-blue-400 hover:bg-blue-500/20 whitespace-nowrap transition cursor-pointer shrink-0 inline-flex items-center gap-1"
                                } else {
                                    "px-3 py-1 rounded-full text-xs font-medium bg-muted/70 text-muted-foreground hover:text-foreground hover:bg-accent whitespace-nowrap transition cursor-pointer shrink-0"
                                },
                                onclick: move |_| {
                                    if is_active {
                                        on_select_topic.call(None);
                                    } else {
                                        on_select_topic.call(Some(tag_click.clone()));
                                    }
                                },
                                if is_interest {
                                    SparklesIcon { class: "w-3 h-3".to_string() }
                                }
                                span { "#{tag}" }
                            }
                        }
                    }
                }
            }
        }
    }
}
