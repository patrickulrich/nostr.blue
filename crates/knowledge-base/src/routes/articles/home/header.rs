use super::feed_loader::{ArticleSort, ArticlesLens, ReadLengthFilter};
use crate::components::icons::{
    BookOpenIcon, ChefHatIcon, FilterIcon, GridIcon, HighlighterIcon, ListIcon, PenSquareIcon,
    RefreshIcon, SearchIcon, XIcon,
};
use crate::components::{PopoverBackdrop, PublishQueueIndicator, WotTogglePill};
use crate::routes::MobileMenuAvatarTrigger;
use crate::stores::settings_store::ArticlesViewMode;
use dioxus::prelude::*;

/// Broadsheet masthead with editorial title, Newspaper Sections strip
/// (Essays · Books & Publications · Highlights · Food & Recipes), and
/// conditional NIP-37 drafts pill.
#[component]
pub fn ArticlesMasthead(drafts_count: usize) -> Element {
    rsx! {
        header { class: "px-4 sm:px-6 lg:px-8 pt-safe-top lg:pt-6 pb-4 border-b border-border/80 bg-background",
            div { class: "max-w-[1280px] mx-auto space-y-3",
                div { class: "lg:hidden flex items-center justify-between h-[52px] -mx-1 border-b border-border/60 mb-2",
                    div { class: "flex items-center gap-2.5",
                        MobileMenuAvatarTrigger {}
                        span { class: "text-base font-bold nb-font-editorial text-foreground", "Articles" }
                    }
                    PublishQueueIndicator {}
                }
                div { class: "flex flex-col sm:flex-row sm:items-end justify-between gap-3",
                    div { class: "space-y-1",
                        div { class: "text-[11px] font-semibold uppercase tracking-[0.18em] text-blue-500",
                            "Long-Form Edition · Nostr Network"
                        }
                        h1 { class: "nb-font-editorial text-3xl sm:text-4xl font-bold tracking-tight text-foreground leading-none",
                            "Articles"
                        }
                        p { class: "text-sm text-muted-foreground pt-0.5",
                            "Essays, independent journalism, and deep dives published natively on NIP-23."
                        }
                    }
                    // Newspaper Sections strip
                    nav {
                        aria_label: "Long-form sections",
                        class: "flex items-center gap-1.5 flex-wrap text-xs",
                        span { class: "inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-full bg-blue-500/12 text-blue-500 font-semibold",
                            "Essays"
                        }
                        Link {
                            to: crate::route_paths::publications_home(),
                            class: "inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition",
                            BookOpenIcon { class: "w-3.5 h-3.5".to_string() }
                            span { "Publications" }
                        }
                        Link {
                            to: crate::route_paths::highlights(None, None),
                            class: "inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition",
                            HighlighterIcon { class: "w-3.5 h-3.5".to_string() }
                            span { "Highlights" }
                        }
                        Link {
                            to: crate::route_paths::recipes_home(),
                            class: "inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition",
                            ChefHatIcon { class: "w-3.5 h-3.5".to_string() }
                            span { "Food & Recipes" }
                        }
                        if drafts_count > 0 {
                            Link {
                                to: crate::route_paths::article_new(None),
                                class: "inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-full bg-amber-500/12 text-amber-600 dark:text-amber-400 font-medium hover:bg-amber-500/20 transition",
                                PenSquareIcon { class: "w-3.5 h-3.5".to_string() }
                                span {
                                    if drafts_count == 1 {
                                        "1 Draft"
                                    } else {
                                        "{drafts_count} Drafts"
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

/// Sticky frosted lens switcher, inline NIP-50 search, Editorial/Stream toggle,
/// Sort & Length popover, and Refresh action.
#[component]
pub fn ArticlesStickyControls(
    effective_lens: ArticlesLens,
    on_select_lens: EventHandler<ArticlesLens>,
    view_mode: ArticlesViewMode,
    on_view_mode_change: EventHandler<ArticlesViewMode>,
    sort: ArticleSort,
    on_sort_change: EventHandler<ArticleSort>,
    length_filter: ReadLengthFilter,
    on_length_change: EventHandler<ReadLengthFilter>,
    search_query: Signal<String>,
    search_open: Signal<bool>,
    is_searching: bool,
    on_search_submit: EventHandler<String>,
    on_search_clear: EventHandler<()>,
    on_refresh: EventHandler<()>,
    reading_list_count: usize,
    show_wot_toggle: bool,
    wot_only: bool,
    on_toggle_wot: EventHandler<()>,
) -> Element {
    let mut show_filter_menu = use_signal(|| false);
    let has_active_filter =
        sort != ArticleSort::Newest || length_filter != ReadLengthFilter::All;

    rsx! {
        div { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-xl border-b border-border",
            div { class: "max-w-[1280px] mx-auto px-4 sm:px-6 lg:px-8 py-2.5 flex flex-wrap items-center justify-between gap-2",
                // Lens switcher buttons (Following / Global / Interests / Reading List)
                nav {
                    aria_label: "Article feed lenses",
                    class: "flex items-center gap-1 overflow-x-auto scrollbar-hide min-w-0",
                    for lens in [
                        ArticlesLens::Following,
                        ArticlesLens::Global,
                        ArticlesLens::Interests,
                        ArticlesLens::ReadingList,
                    ] {
                        {
                            let active = effective_lens == lens;
                            let label = lens.label();
                            rsx! {
                                button {
                                    key: "{label}",
                                    r#type: "button",
                                    aria_pressed: "{active}",
                                    class: if active {
                                        "px-3 py-1.5 rounded-full text-xs sm:text-sm bg-blue-500/12 text-blue-500 font-semibold whitespace-nowrap transition cursor-pointer inline-flex items-center gap-1.5"
                                    } else {
                                        "px-3 py-1.5 rounded-full text-xs sm:text-sm text-muted-foreground hover:text-foreground hover:bg-accent whitespace-nowrap transition cursor-pointer inline-flex items-center gap-1.5"
                                    },
                                    onclick: move |_| on_select_lens.call(lens),
                                    span { "{label}" }
                                    if lens == ArticlesLens::ReadingList && reading_list_count > 0 {
                                        span { class: "px-1.5 py-0.2 text-[10px] rounded-full bg-blue-500/15 text-blue-500 tabular-nums",
                                            "{reading_list_count}"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // Right-hand utility cluster
                div { class: "flex items-center gap-1.5 shrink-0 ml-auto",
                    if show_wot_toggle {
                        WotTogglePill {
                            active: wot_only,
                            compact: true,
                            on_toggle: move |_| on_toggle_wot.call(()),
                        }
                    }
                    if *search_open.read() {
                        div { class: "relative flex items-center",
                            SearchIcon { class: "w-4 h-4 text-muted-foreground absolute left-2.5 pointer-events-none".to_string() }
                            input {
                                r#type: "text",
                                class: "w-44 sm:w-60 pl-8 pr-7 py-1.5 text-xs sm:text-sm rounded-full bg-muted/70 border border-border focus:outline-hidden focus:ring-2 focus:ring-blue-500/40 transition",
                                placeholder: "Search articles…",
                                value: "{search_query}",
                                oninput: move |e| search_query.set(e.value()),
                                onkeydown: move |e: KeyboardEvent| {
                                    if e.key() == Key::Enter {
                                        on_search_submit.call(search_query.read().clone());
                                    } else if e.key() == Key::Escape {
                                        on_search_clear.call(());
                                        search_open.set(false);
                                    }
                                },
                            }
                            button {
                                r#type: "button",
                                aria_label: "Close search",
                                class: "absolute right-2 p-0.5 text-muted-foreground hover:text-foreground cursor-pointer",
                                onclick: move |_| {
                                    on_search_clear.call(());
                                    search_open.set(false);
                                },
                                XIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }
                    } else {
                        button {
                            r#type: "button",
                            aria_label: "Search articles",
                            title: "Search articles",
                            class: "p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                            onclick: move |_| search_open.set(true),
                            SearchIcon { class: "w-4 h-4".to_string() }
                        }
                    }

                    // Editorial vs Stream layout switch (hidden on Reading List)
                    if effective_lens != ArticlesLens::ReadingList {
                        div { class: "hidden sm:flex items-center border border-border rounded-full p-0.5 bg-muted/40",
                            button {
                                r#type: "button",
                                aria_label: "Editorial broadsheet view",
                                title: "Editorial broadsheet view",
                                class: if view_mode == ArticlesViewMode::Editorial {
                                    "p-1.5 rounded-full bg-background text-blue-500 shadow-xs transition cursor-pointer"
                                } else {
                                    "p-1.5 rounded-full text-muted-foreground hover:text-foreground transition cursor-pointer"
                                },
                                onclick: move |_| on_view_mode_change.call(ArticlesViewMode::Editorial),
                                GridIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                            button {
                                r#type: "button",
                                aria_label: "Stream reading list view",
                                title: "Stream view",
                                class: if view_mode == ArticlesViewMode::Stream {
                                    "p-1.5 rounded-full bg-background text-blue-500 shadow-xs transition cursor-pointer"
                                } else {
                                    "p-1.5 rounded-full text-muted-foreground hover:text-foreground transition cursor-pointer"
                                },
                                onclick: move |_| on_view_mode_change.call(ArticlesViewMode::Stream),
                                ListIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }

                        // Sort & Length popover
                        div { class: "relative",
                            button {
                                r#type: "button",
                                aria_label: "Sort and filter articles",
                                title: "Sort & reading length",
                                class: if has_active_filter {
                                    "p-2 rounded-full bg-blue-500/12 text-blue-500 transition cursor-pointer"
                                } else {
                                    "p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer"
                                },
                                onclick: move |_| {
                                    let open = *show_filter_menu.peek();
                                    show_filter_menu.set(!open);
                                },
                                FilterIcon { class: "w-4 h-4".to_string() }
                            }
                            if *show_filter_menu.read() {
                                PopoverBackdrop {
                                    on_close: move |_| show_filter_menu.set(false),
                                    z_class: "z-30".to_string(),
                                    div {}
                                }
                                div {
                                    class: "absolute right-0 mt-2 w-56 rounded-2xl bg-card border border-border shadow-xl p-3 space-y-3 z-40",
                                    onclick: move |e: MouseEvent| e.stop_propagation(),
                                    div { class: "space-y-1.5",
                                        div { class: "text-[11px] font-semibold uppercase tracking-wider text-muted-foreground px-1",
                                            "Sort By"
                                        }
                                        for opt in [ArticleSort::Newest, ArticleSort::MostZapped, ArticleSort::MostDiscussed] {
                                            {
                                                let active = sort == opt;
                                                rsx! {
                                                    button {
                                                        key: "{opt.label()}",
                                                        r#type: "button",
                                                        class: if active {
                                                            "w-full text-left px-2.5 py-1.5 rounded-lg text-xs font-semibold bg-blue-500/12 text-blue-500 cursor-pointer"
                                                        } else {
                                                            "w-full text-left px-2.5 py-1.5 rounded-lg text-xs text-foreground hover:bg-accent cursor-pointer"
                                                        },
                                                        onclick: move |_| {
                                                            on_sort_change.call(opt);
                                                            show_filter_menu.set(false);
                                                        },
                                                        "{opt.label()}"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    div { class: "border-t border-border pt-2.5 space-y-1.5",
                                        div { class: "text-[11px] font-semibold uppercase tracking-wider text-muted-foreground px-1",
                                            "Reading Time"
                                        }
                                        for opt in [ReadLengthFilter::All, ReadLengthFilter::Quick, ReadLengthFilter::DeepDive] {
                                            {
                                                let active = length_filter == opt;
                                                rsx! {
                                                    button {
                                                        key: "{opt.label()}",
                                                        r#type: "button",
                                                        class: if active {
                                                            "w-full text-left px-2.5 py-1.5 rounded-lg text-xs font-semibold bg-blue-500/12 text-blue-500 cursor-pointer"
                                                        } else {
                                                            "w-full text-left px-2.5 py-1.5 rounded-lg text-xs text-foreground hover:bg-accent cursor-pointer"
                                                        },
                                                        onclick: move |_| {
                                                            on_length_change.call(opt);
                                                            show_filter_menu.set(false);
                                                        },
                                                        "{opt.label()}"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    button {
                        r#type: "button",
                        aria_label: "Refresh articles",
                        title: "Refresh",
                        class: "p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                        onclick: move |_| on_refresh.call(()),
                        RefreshIcon {
                            class: if is_searching {
                                "w-4 h-4 animate-spin text-blue-500".to_string()
                            } else {
                                "w-4 h-4".to_string()
                            },
                        }
                    }
                }
            }
        }
    }
}
