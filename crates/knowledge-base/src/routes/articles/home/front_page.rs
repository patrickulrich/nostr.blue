use crate::components::{
    ArticleCard, ArticleCardSkeleton, ArticleCardVariant, ArticleStreamRowSkeleton, LoadMoreNotice,
};
use crate::hooks::{use_windowed_list_scoped, WindowConfig};
use crate::services::aggregation::InteractionCounts;
use crate::stores::settings_store::ArticlesViewMode;
use crate::utils::article_meta::get_coordinate;
use dioxus::prelude::*;
use nostr_sdk::prelude::Event;
use std::collections::HashMap;

/// Broadsheet Front Page (Lead Story + 3 Recent Dispatches) + windowed editorial grid
/// or Stream-mode reading rows.
#[component]
pub fn ArticlesEditorialContent(
    articles: Vec<Event>,
    view_mode: ArticlesViewMode,
    is_filtered: bool,
    #[props(default = false)] show_wot_cue: bool,
    counts: HashMap<String, InteractionCounts>,
    progress_map: HashMap<String, u8>,
    on_tag_click: EventHandler<String>,
    has_more: bool,
    loading_more: bool,
    load_more_error: bool,
    sentinel_id: String,
    on_retry_load_more: EventHandler<()>,
) -> Element {
    let show_front_page =
        view_mode == ArticlesViewMode::Editorial && !is_filtered && articles.len() >= 4;

    let tail_slice: &[Event] = if show_front_page {
        &articles[4..]
    } else {
        &articles[..]
    };

    let list_id = use_hook(|| format!("nb-articles-tail-{}", uuid::Uuid::new_v4()));
    let head_key = tail_slice.first().map(|e| e.id.to_hex());
    let estimated_height = match view_mode {
        ArticlesViewMode::Editorial => 220.0,
        ArticlesViewMode::Stream => 190.0,
    };
    let window = use_windowed_list_scoped(
        tail_slice.len(),
        head_key,
        Some(list_id.clone()),
        WindowConfig {
            estimated_item_height_px: estimated_height,
            ..WindowConfig::FEED
        },
    );
    let visible_tail = &tail_slice[window.range()];

    let lookup_progress = |ev: &Event| -> Option<u8> {
        get_coordinate(ev).and_then(|c| progress_map.get(&c).copied())
    };

    rsx! {
        div { class: "space-y-8",
            // Above-the-fold Newspaper Front Page Hero (Editorial mode, unfiltered, >= 4 essays)
            if show_front_page {
                section {
                    aria_label: "Front page featured essays",
                    class: "grid grid-cols-1 lg:grid-cols-12 gap-6 items-stretch",
                    div { class: "lg:col-span-8",
                        for lead in std::iter::once(&articles[0]) {
                            ArticleCard {
                                key: "lead-{lead.id}",
                                event: lead.clone(),
                                variant: ArticleCardVariant::Featured,
                                counts: counts.get(&lead.id.to_hex()).cloned(),
                                progress_pct: lookup_progress(lead),
                                show_wot_cue,
                                on_tag_click: Some(on_tag_click),
                            }
                        }
                    }
                    aside {
                        aria_label: "Recent dispatches",
                        class: "lg:col-span-4 bg-card rounded-2xl border border-border p-5 flex flex-col",
                        div { class: "flex items-center justify-between pb-3 mb-1 border-b-2 border-foreground/15",
                            h2 { class: "text-[11px] font-bold uppercase tracking-[0.16em] text-muted-foreground",
                                "Recent Dispatches"
                            }
                            span { class: "text-[11px] text-blue-500 font-semibold", "Latest" }
                        }
                        div { class: "divide-y divide-border/70 flex-1 flex flex-col justify-between",
                            for dispatch in &articles[1..4] {
                                ArticleCard {
                                    key: "dispatch-{dispatch.id}",
                                    event: dispatch.clone(),
                                    variant: ArticleCardVariant::Dispatch,
                                    counts: counts.get(&dispatch.id.to_hex()).cloned(),
                                    progress_pct: lookup_progress(dispatch),
                                    show_wot_cue,
                                    on_tag_click: Some(on_tag_click),
                                }
                            }
                        }
                    }
                }

                if !tail_slice.is_empty() {
                    div { class: "flex items-center gap-4 pt-2",
                        div { class: "h-px flex-1 bg-border" }
                        span { class: "text-[11px] font-bold uppercase tracking-[0.18em] text-muted-foreground shrink-0",
                            "Latest Essays"
                        }
                        div { class: "h-px flex-1 bg-border" }
                    }
                }
            }

            // Virtualized tail (Editorial grid OR Medium-style Stream rows)
            if !tail_slice.is_empty() {
                div {
                    id: "{list_id}",
                    class: if view_mode == ArticlesViewMode::Stream {
                        "max-w-[820px] mx-auto"
                    } else {
                        ""
                    },
                    if window.top_spacer_px > 0.0 {
                        div {
                            aria_hidden: "true",
                            style: "height: {window.top_spacer_px:.0}px;",
                        }
                    }
                    if view_mode == ArticlesViewMode::Stream {
                        div { class: "divide-y divide-border/60",
                            for (offset, article) in visible_tail.iter().enumerate() {
                                div {
                                    key: "{article.id}",
                                    class: "nb-virtual-item",
                                    "data-virtual-index": "{window.start + offset}",
                                    ArticleCard {
                                        event: article.clone(),
                                        variant: ArticleCardVariant::StreamRow,
                                        counts: counts.get(&article.id.to_hex()).cloned(),
                                        progress_pct: lookup_progress(article),
                                        show_wot_cue,
                                        on_tag_click: Some(on_tag_click),
                                    }
                                }
                            }
                        }
                    } else {
                        div { class: "grid grid-cols-1 md:grid-cols-2 xl:grid-cols-3 gap-5",
                            for (offset, article) in visible_tail.iter().enumerate() {
                                div {
                                    key: "{article.id}",
                                    class: "nb-virtual-item",
                                    "data-virtual-index": "{window.start + offset}",
                                    ArticleCard {
                                        event: article.clone(),
                                        variant: ArticleCardVariant::Standard,
                                        counts: counts.get(&article.id.to_hex()).cloned(),
                                        progress_pct: lookup_progress(article),
                                        show_wot_cue,
                                        on_tag_click: Some(on_tag_click),
                                    }
                                }
                            }
                        }
                    }
                    if window.bottom_spacer_px > 0.0 {
                        div {
                            aria_hidden: "true",
                            style: "height: {window.bottom_spacer_px:.0}px;",
                        }
                    }
                }
            }

            // Pagination footer
            if has_more {
                if load_more_error {
                    LoadMoreNotice {
                        on_retry: move |_| on_retry_load_more.call(()),
                    }
                }
                div {
                    id: "{sentinel_id}",
                    class: "py-4",
                    if loading_more {
                        if view_mode == ArticlesViewMode::Stream {
                            div { class: "max-w-[820px] mx-auto space-y-2",
                                for i in 0..3 {
                                    ArticleStreamRowSkeleton { key: "more-stream-{i}" }
                                }
                            }
                        } else {
                            div { class: "grid grid-cols-1 md:grid-cols-2 xl:grid-cols-3 gap-5",
                                for i in 0..3 {
                                    ArticleCardSkeleton { key: "more-grid-{i}" }
                                }
                            }
                        }
                    }
                }
            } else if !articles.is_empty() {
                div { class: "text-center py-8 text-xs uppercase tracking-[0.16em] text-muted-foreground",
                    "End of edition"
                }
            }
        }
    }
}
