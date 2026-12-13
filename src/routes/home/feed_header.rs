use crate::hooks::UserList;
use crate::routes::home::types::FeedType;
use crate::stores::relay;
use crate::stores::ui::i18n::tr;
use crate::utils::get_item_count;
use dioxus::prelude::*;
use dioxus_primitives::popover::{PopoverContent, PopoverRoot, PopoverTrigger};
use dioxus_primitives::{ContentAlign, ContentSide};

#[component]
pub(super) fn HomeFeedHeader(
    is_authenticated: bool,
    mut feed_type: Signal<FeedType>,
    feed_loading: bool,
    people_lists: Memo<Vec<UserList>>,
    relay_lists: Memo<Vec<UserList>>,
    on_refresh: EventHandler<()>,
) -> Element {
    let mut show_dropdown = use_signal(|| false);
    let relay_url_input = use_signal(String::new);

    rsx! {
        div { class: "sticky top-0 z-20 bg-background/80 backdrop-blur-sm border-b border-border",
            div { class: "px-4 py-3 flex items-center justify-between",
                if is_authenticated {
                    PopoverRoot {
                        is_modal: false,
                        open: Some(*show_dropdown.read()),
                        on_open_change: move |open: bool| show_dropdown.set(open),
                        class: "relative",
                        PopoverTrigger {
                            class: "text-xl font-bold flex items-center gap-2 hover:bg-accent px-3 py-1 rounded-lg transition cursor-pointer",
                            aria_expanded: *show_dropdown.read(),
                            aria_haspopup: "dialog",
                            "{feed_type.read().label()}"
                            span { class: "text-sm", aria_hidden: "true",
                                if *show_dropdown.read() {
                                    "▲"
                                } else {
                                    "▼"
                                }
                            }
                        }
                        PopoverContent {
                            side: ContentSide::Bottom,
                            align: ContentAlign::Start,
                            class: "absolute top-full left-0 mt-2 bg-card border border-border rounded-lg shadow-lg min-w-[220px] overflow-hidden z-30".to_string(),
                                button {
                                    class: "w-full px-4 py-3 text-left hover:bg-accent transition flex items-center justify-between",
                                    onclick: move |_| {
                                        feed_type.set(FeedType::Following);
                                        show_dropdown.set(false);
                                    },
                                    div {
                                        div { class: "font-medium", "{tr(\"feed.following\")}" }
                                        div { class: "text-xs text-muted-foreground",
                                            "{tr(\"feed.following_desc\")}"
                                        }
                                    }
                                    if *feed_type.read() == FeedType::Following {
                                        span { "✓" }
                                    }
                                }
                                div { class: "border-t border-border" }
                                button {
                                    class: "w-full px-4 py-3 text-left hover:bg-accent transition flex items-center justify-between",
                                    onclick: move |_| {
                                        feed_type.set(FeedType::FollowingWithReplies);
                                        show_dropdown.set(false);
                                    },
                                    div {
                                        div { class: "font-medium", "{tr(\"feed.following_replies\")}" }
                                        div { class: "text-xs text-muted-foreground",
                                            "{tr(\"feed.following_replies_desc\")}"
                                        }
                                    }
                                    if *feed_type.read() == FeedType::FollowingWithReplies {
                                        span { "✓" }
                                    }
                                }
                                div { class: "border-t border-border" }
                                button {
                                    class: "w-full px-4 py-3 text-left hover:bg-accent transition flex items-center justify-between",
                                    onclick: move |_| {
                                        feed_type.set(FeedType::Global);
                                        show_dropdown.set(false);
                                    },
                                    div {
                                        div { class: "font-medium", "{tr(\"feed.global\")}" }
                                        div { class: "text-xs text-muted-foreground",
                                            "{tr(\"feed.global_desc\")}"
                                        }
                                    }
                                    if *feed_type.read() == FeedType::Global {
                                        span { "✓" }
                                    }
                                }
                                if !people_lists.read().is_empty() {
                                    div { class: "border-t border-border" }
                                    div { class: "px-4 py-2 text-xs font-semibold text-muted-foreground uppercase tracking-wide",
                                        "{tr(\"feed.your_lists\")}"
                                    }
                                    for list in people_lists.read().iter() {
                                        {
                                            let list_for_select = list.clone();
                                            let list_for_check = list.clone();
                                            let display_count = match list.total_member_count {
                                                Some(count) => count.to_string(),
                                                None if list.has_private_content => {
                                                    format!("{}+", get_item_count(&list.tags))
                                                }
                                                None => get_item_count(&list.tags).to_string(),
                                            };
                                            rsx! {
                                                button {
                                                    key: "{list.id}",
                                                    class: "w-full px-4 py-3 text-left hover:bg-accent transition flex items-center justify-between",
                                                    onclick: move |_| {
                                                        feed_type.set(FeedType::PeopleList(Box::new(list_for_select.clone())));
                                                        show_dropdown.set(false);
                                                    },
                                                    div {
                                                        div { class: "font-medium flex items-center gap-2",
                                                            "👥 {list.name}"
                                                            if list.has_private_content {
                                                                span { class: "text-sm", title: "Has private members", "🔒" }
                                                            }
                                                        }
                                                        div { class: "text-xs text-muted-foreground", "{display_count} members" }
                                                    }
                                                    if matches!(
                                                        feed_type.read().clone(),
                                                        FeedType::PeopleList(ref l)
                                                        if l.id == list_for_check.id
                                                    ) {
                                                        span { "✓" }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                                {
                                    let favorite_relays = {
                                        use dioxus::prelude::ReadableExt;
                                        let relays = relay::nip65::FAVORITE_RELAYS.peek().clone();
                                        if relays.is_empty() {
                                            relay::nip65::default_favorite_relays()
                                        } else {
                                            relays
                                        }
                                    };
                                    let rlists = relay_lists.read().clone();
                                    let has_relay_entries =
                                        !favorite_relays.is_empty() || !rlists.is_empty();
                                    rsx! {
                                        if has_relay_entries {
                                            div { class: "border-t border-border" }
                                            div { class: "px-4 py-2 text-xs font-semibold text-muted-foreground uppercase tracking-wide",
                                                "{tr(\"feed.relay_feeds\")}"
                                            }
                                        }
                                        for url in &favorite_relays {
                                            {
                                                let url_for_click = url.clone();
                                                let url_for_check = url.clone();
                                                let domain = url
                                                    .trim_start_matches("wss://")
                                                    .trim_start_matches("ws://")
                                                    .trim_end_matches('/')
                                                    .to_string();
                                                rsx! {
                                                    button {
                                                        key: "fav-{url}",
                                                        class: "w-full px-4 py-3 text-left hover:bg-accent transition flex items-center justify-between",
                                                        onclick: move |_| {
                                                            feed_type.set(FeedType::RelayFeed {
                                                                url: url_for_click.clone(),
                                                                name: domain.clone(),
                                                            });
                                                            show_dropdown.set(false);
                                                        },
                                                        div {
                                                            div { class: "font-medium", "📡 {domain}" }
                                                            div { class: "text-xs text-muted-foreground truncate", "{url}" }
                                                        }
                                                        if matches!(
                                                            feed_type.read().clone(),
                                                            FeedType::RelayFeed { ref url, .. } if url == &url_for_check
                                                        ) {
                                                            span { "✓" }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                        for list in rlists.iter() {
                                            {
                                                let list_relay_urls: Vec<String> = list
                                                    .tags
                                                    .iter()
                                                    .filter_map(|tag| {
                                                        let s = tag.as_slice();
                                                        if s.first().map(|v| v.as_str()) == Some("relay") {
                                                            s.get(1).map(|v| v.to_string())
                                                        } else {
                                                            None
                                                        }
                                                    })
                                                    .collect();
                                                let list_name_for_set = list.name.clone();
                                                let list_name_for_check = list.name.clone();
                                                let list_urls_for_set = list_relay_urls.clone();
                                                let list_urls_for_check = list_relay_urls.clone();
                                                let relay_count = list_relay_urls.len();
                                                rsx! {
                                                    button {
                                                        key: "rlist-{list.id}",
                                                        class: "w-full px-4 py-3 text-left hover:bg-accent transition flex items-center justify-between",
                                                        onclick: move |_| {
                                                            if !list_urls_for_set.is_empty() {
                                                                feed_type.set(FeedType::RelaySetFeed {
                                                                    name: list_name_for_set.clone(),
                                                                    urls: list_urls_for_set.clone(),
                                                                });
                                                                show_dropdown.set(false);
                                                            }
                                                        },
                                                        div {
                                                            div { class: "font-medium", "📡 {list.name}" }
                                                            div { class: "text-xs text-muted-foreground", "{relay_count} relays" }
                                                        }
                                                        if matches!(
                                                            feed_type.read().clone(),
                                                            FeedType::RelaySetFeed { ref name, ref urls, .. }
                                                            if name == &list_name_for_check && urls == &list_urls_for_check
                                                        ) {
                                                            span { "✓" }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                        {
                                            let mut input_url = relay_url_input;
                                            rsx! {
                                                div { class: "border-t border-border" }
                                                div { class: "px-4 py-2 flex gap-2",
                                                    input {
                                                        class: "flex-1 text-sm px-3 py-2 bg-muted border border-border rounded-lg focus:outline-none focus:ring-1 focus:ring-primary",
                                                        r#type: "text",
                                                        placeholder: "wss://relay.example.com",
                                                        value: "{input_url}",
                                                        oninput: move |e| {
                                                            input_url.set(e.value());
                                                        },
                                                    }
                                                    button {
                                                        class: "px-3 py-2 text-sm bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition",
                                                        onclick: move |_| {
                                                            let url = input_url.read().clone();
                                                            if !url.is_empty() {
                                                                let domain = url
                                                                    .trim_start_matches("wss://")
                                                                    .trim_start_matches("ws://")
                                                                    .trim_end_matches('/')
                                                                    .to_string();
                                                                feed_type.set(FeedType::RelayFeed {
                                                                    url: url.clone(),
                                                                    name: domain,
                                                                });
                                                                show_dropdown.set(false);
                                                                input_url.set(String::new());
                                                            }
                                                        },
                                                        "{tr(\"feed.go\")}"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                        }
                    }
                } else {
                    h2 { class: "text-xl font-bold", "{tr(\"nav.home\")}" }
                }
                if is_authenticated {
                    button {
                        class: "p-2 hover:bg-accent rounded-lg transition disabled:opacity-50",
                        disabled: feed_loading,
                        onclick: move |_| on_refresh.call(()),
                        title: "{tr(\"feed.refresh\")}",
                        if feed_loading {
                            span { class: "inline-block w-5 h-5 border-2 border-current border-t-transparent rounded-full animate-spin" }
                        } else {
                            "🔄"
                        }
                    }
                }
            }
        }
    }
}
