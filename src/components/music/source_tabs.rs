use crate::stores::auth_store;
use dioxus::prelude::*;
/// Discovery section tabs (Trending, V4V, Explore, Following, Library)
#[derive(Clone, Debug, PartialEq, Default)]
pub enum DiscoveryTab {
    #[default]
    Trending,
    V4v,
    Explore,
    Following,
    Library,
}
#[derive(Props, Clone, PartialEq)]
pub struct DiscoveryTabsProps {
    pub selected: DiscoveryTab,
    pub on_change: EventHandler<DiscoveryTab>,
}
#[component]
pub fn DiscoveryTabs(props: DiscoveryTabsProps) -> Element {
    let is_authenticated = auth_store::AUTH_STATE.read().is_authenticated;
    let tabs = if is_authenticated {
        vec![
            (DiscoveryTab::Trending, "Trending"),
            (DiscoveryTab::V4v, "V4V"),
            (DiscoveryTab::Explore, "Explore"),
            (DiscoveryTab::Following, "Following"),
            (DiscoveryTab::Library, "Library"),
        ]
    } else {
        vec![
            (DiscoveryTab::Trending, "Trending"),
            (DiscoveryTab::V4v, "V4V"),
            (DiscoveryTab::Explore, "Explore"),
        ]
    };
    rsx! {
        div { class: "flex items-center gap-1 border-b border-border",
            for (tab , label) in tabs {
                button {
                    key: "{label}",
                    class: if props.selected == tab { "px-4 py-3 text-sm font-medium text-foreground border-b-2 border-primary transition" } else { "px-4 py-3 text-sm font-medium text-muted-foreground hover:text-foreground transition" },
                    onclick: {
                        let tab = tab.clone();
                        move |_| props.on_change.call(tab.clone())
                    },
                    "{label}"
                }
            }
        }
    }
}
