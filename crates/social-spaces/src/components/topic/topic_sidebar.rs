//! Topic Sidebar Component
//! Left sidebar showing subscribed topics, trending topics, search, and topic info
use crate::components::topic::TopicInfoCard;
use crate::stores::topic_store::{
    fetch_topic_metadata, get_cached_topic_metadata, get_subscribed_topic_names,
    LOADING_SUBSCRIPTIONS,
};
use dioxus::prelude::*;
use nostrblue_core::stores::ui::i18n::tr;

fn nav_class(active: bool, extra: &str) -> String {
    let base = "px-4 py-2 text-sm rounded-full hover:bg-accent transition";
    if active {
        format!("{base} bg-accent font-medium {extra}")
    } else {
        format!("{base} {extra}")
    }
}

/// Sidebar for topic navigation
#[component]
pub fn TopicSidebar(#[props(default)] current_topic: Option<String>) -> Element {
    let subscribed = get_subscribed_topic_names();
    let loading = *LOADING_SUBSCRIPTIONS.read();
    let current_path = router().full_route_string();
    let base_path = current_path.split('?').next().unwrap_or(&current_path);
    let mut metadata = use_signal(|| None::<crate::stores::topic_store::TopicMetadata>);
    let mut meta_loading = use_signal(|| false);
    let topic_for_meta = current_topic.clone();

    use_effect(use_reactive!(|(topic_for_meta,)| {
        let topic = match &topic_for_meta {
            Some(t) => t.clone(),
            None => return,
        };
        if let Some(cached) = get_cached_topic_metadata(&topic) {
            metadata.set(Some(cached));
            return;
        }
        meta_loading.set(true);
        spawn(async move {
            let result = fetch_topic_metadata(&topic).await;
            metadata.set(result);
            meta_loading.set(false);
        });
    }));

    let home_class = nav_class(base_path == "/topics", "");
    let popular_class = nav_class(base_path == "/topics/popular", "");
    let browse_class = nav_class(base_path == "/topics/browse", "");
    let discover_class = nav_class(base_path == "/topics/discover", "");
    let search_class = nav_class(base_path == "/topics/search", "");
    let new_post_class = nav_class(base_path == "/topics/new", "text-primary font-medium");

    rsx! {
        div {
            class: "flex flex-col gap-4",
            // Navigation links
            div {
                class: "bg-card border border-border rounded-lg p-3",
                h3 { class: "text-sm font-semibold text-foreground mb-2", "Topics" }
                nav {
                    class: "flex flex-col gap-1",
                    Link {
                        to: crate::route_paths::topics_home(),
                        class: "{home_class}",
                        "Home"
                    }
                    Link {
                        to: crate::route_paths::topics_popular(),
                        class: "{popular_class}",
                        "Popular"
                    }
                    Link {
                        to: crate::route_paths::topics_browse(),
                        class: "{browse_class}",
                        "Browse"
                    }
                    Link {
                        to: crate::route_paths::topic_discover(),
                        class: "{discover_class}",
                        {tr("spaces.discover")}
                    }
                    Link {
                        to: crate::route_paths::topic_search(),
                        class: "{search_class}",
                        "Search"
                    }
                    Link {
                        to: crate::route_paths::topic_new_post(),
                        class: "{new_post_class}",
                        "+ New Post"
                    }
                    Link {
                        to: crate::route_paths::topic_create(),
                        class: "px-4 py-2 text-sm rounded-full hover:bg-accent transition text-primary",
                        "+ Create Topic"
                    }
                }
            }
            // Topic info card (when viewing a specific topic)
            if let Some(_topic_name) = &current_topic {
                if let Some(meta) = &*metadata.read() {
                    TopicInfoCard {
                        metadata: meta.clone(),
                    }
                } else if *meta_loading.read() {
                    div {
                        class: "bg-card border border-border rounded-lg p-3",
                        span { class: "text-xs text-muted-foreground", "Loading info..." }
                    }
                }
            }
            // Subscribed topics
            if !subscribed.is_empty() || loading {
                div {
                    class: "bg-card border border-border rounded-lg p-3",
                    h3 { class: "text-sm font-semibold text-foreground mb-2", "Your Topics" }
                    if loading {
                        div {
                            class: "text-sm text-muted-foreground",
                            {tr("common.loading")}
                        }
                    } else {
                        div {
                            class: "flex flex-col gap-1",
                            for topic in &subscribed {
                                {
                                    let is_active = current_topic.as_ref() == Some(topic);
                                    let link_class = nav_class(is_active, "");
                                    rsx! {
                                        Link {
                                            key: "{topic}",
                                            to: crate::route_paths::topic_feed(topic),
                                            class: "{link_class}",
                                            "#{topic}"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            // Trending topics
            {
                let trending: Vec<(String, usize)> =
                    crate::stores::social::topic_store::snapshot_discovered_topics(10)
                        .into_iter()
                        .map(|info| (info.name, info.post_count))
                        .collect();
                if !trending.is_empty() {
                    rsx! {
                        div {
                            class: "bg-card border border-border rounded-lg p-3",
                            h3 { class: "text-sm font-semibold text-foreground mb-2", "Trending" }
                            div {
                                class: "flex flex-col gap-1",
                                for (name, count) in &trending {
                                    Link {
                                        key: "{name}",
                                        to: crate::route_paths::topic_feed(name),
                                        class: "flex items-center justify-between px-4 py-2 text-sm rounded-full hover:bg-accent transition",
                                        span { "#{name}" }
                                        span { class: "text-xs text-muted-foreground",
                                            if *count == 1 { "{count} post" } else { "{count} posts" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                } else {
                    rsx! {}
                }
            }
        }
    }
}
