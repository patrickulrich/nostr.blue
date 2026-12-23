//! Shared Tier-3 Horizontal Domain Boards Rail (Design Guide §15)
//! Embeds a quiet, compact horizontal collection rail for a specific board domain
//! (e.g. Cookbooks in `/recipes`, Trip Boards in `/places`, or quiet below-the-fold Moodboards in `/photos`).
use crate::components::icons::{ChevronRightAlt2Icon, PinIcon, UsersIcon};
use crate::hooks::use_stale_guard;
use crate::routes::Route;
use crate::stores::nostr_client;
use crate::stores::pin_boards_store::{
    fetch_pinboards_by_domain, preset_for, BoardDomainId, Pinboard,
};
use dioxus::prelude::*;

#[derive(Props, Clone, PartialEq)]
pub struct DomainBoardsRailProps {
    pub domain: BoardDomainId,
    /// Optional heading override (defaults to preset plural label)
    #[props(default)]
    pub heading: Option<String>,
    /// Optional quiet subtitle
    #[props(default)]
    pub subtitle: Option<String>,
    /// Maximum boards to fetch
    #[props(default = 12)]
    pub limit: usize,
    /// Hide the rail completely if no boards are found (keeps quiet surfaces clean)
    #[props(default = true)]
    pub hide_when_empty: bool,
}

#[component]
pub fn DomainBoardsRail(props: DomainBoardsRailProps) -> Element {
    let mut boards = use_signal(Vec::<Pinboard>::new);
    let mut loading = use_signal(|| true);
    let guard = use_stale_guard();
    let domain = props.domain;
    let limit = props.limit;
    let preset = preset_for(domain);

    use_effect(use_reactive(&domain, move |dom| {
        if !*nostr_client::CLIENT_INITIALIZED.read() {
            return;
        }
        let stamp = guard.bump();
        loading.set(true);
        spawn(async move {
            match fetch_pinboards_by_domain(dom, limit).await {
                Ok(found) => {
                    if !guard.is_stale(stamp) {
                        boards.set(found);
                    }
                }
                Err(e) => {
                    log::debug!("DomainBoardsRail fetch failed for {:?}: {}", dom, e);
                }
            }
            if !guard.is_stale(stamp) {
                loading.set(false);
            }
        });
    }));

    let items = boards.read().clone();
    if !*loading.read() && items.is_empty() && props.hide_when_empty {
        return rsx! {};
    }

    let heading_text = props
        .heading
        .clone()
        .unwrap_or_else(|| preset.plural_name.to_string());

    rsx! {
        section { class: "space-y-3 py-4",
            div { class: "flex items-end justify-between gap-3",
                div { class: "min-w-0",
                    h3 { class: "text-sm font-semibold text-foreground flex items-center gap-1.5",
                        PinIcon { class: "w-4 h-4 text-primary shrink-0".to_string(), filled: false }
                        span { class: "truncate", "{heading_text}" }
                    }
                    if let Some(ref sub) = props.subtitle {
                        p { class: "text-xs text-muted-foreground mt-0.5 truncate", "{sub}" }
                    }
                }
                Link {
                    to: Route::PinBoardsHome {},
                    class: "inline-flex items-center gap-0.5 text-xs font-medium text-primary hover:underline shrink-0",
                    "View all"
                    ChevronRightAlt2Icon { class: "w-3.5 h-3.5".to_string() }
                }
            }

            if *loading.read() {
                div { class: "flex gap-3 overflow-x-auto pb-1 scrollbar-none",
                    for i in 0..4 {
                        div {
                            key: "rail-skel-{i}",
                            class: "w-48 shrink-0 rounded-xl border border-border/60 bg-card overflow-hidden animate-pulse",
                            div { class: "h-24 bg-muted" }
                            div { class: "p-2.5 space-y-1.5",
                                div { class: "h-3.5 w-3/4 bg-muted rounded" }
                                div { class: "h-3 w-1/2 bg-muted rounded" }
                            }
                        }
                    }
                }
            } else {
                div { class: "flex gap-3 overflow-x-auto pb-1 scrollbar-none",
                    for board in items.iter() {
                        Link {
                            key: "{board.a_tag}",
                            to: Route::PinBoardDetail { naddr: board.naddr.clone() },
                            class: "group w-48 shrink-0 rounded-xl border border-border/70 bg-card overflow-hidden hover:border-primary/40 hover:shadow-sm transition flex flex-col",
                            div { class: "relative h-24 w-full bg-muted overflow-hidden",
                                if let Some(ref img) = board.image {
                                    img {
                                        src: "{img}",
                                        alt: "{board.display_title()}",
                                        class: "w-full h-full object-cover group-hover:scale-105 transition-transform duration-300",
                                        loading: "lazy",
                                    }
                                } else {
                                    div { class: "w-full h-full bg-gradient-to-br from-primary/20 via-muted to-accent/30 flex items-center justify-center",
                                        PinIcon { class: "w-6 h-6 text-muted-foreground/50".to_string(), filled: false }
                                    }
                                }
                                if board.collaborative {
                                    span { class: "absolute top-1.5 right-1.5 inline-flex items-center gap-1 px-1.5 py-0.5 rounded-full text-[10px] font-semibold bg-background/85 backdrop-blur-sm text-foreground",
                                        UsersIcon { class: "w-2.5 h-2.5 text-primary".to_string() }
                                        "Collab"
                                    }
                                }
                            }
                            div { class: "p-2.5",
                                p { class: "text-xs font-semibold text-foreground truncate group-hover:text-primary transition-colors",
                                    "{board.display_title()}"
                                }
                                if let Some(ref desc) = board.description {
                                    p { class: "text-[11px] text-muted-foreground line-clamp-1 mt-0.5",
                                        "{desc}"
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
