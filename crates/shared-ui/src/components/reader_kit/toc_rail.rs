//! Table of Contents & scroll-spy progress tracker for `ArticleViewer`.

use crate::components::markdown_enhancements::scroll_to_heading_id;
use crate::platform::editor_dom::js_string_literal;
use crate::utils::markdown::ArticleHeading;
use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

/// Streamed scroll telemetry emitted by [`scroll_tracker_script`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArticleScrollTelemetry {
    pub scroll_pct: u8,
    pub active_heading: Option<String>,
    pub compact_header: bool,
}

/// Build a `document::eval` script that tracks scroll reading progress,
/// header compaction threshold, and active heading ID with `requestAnimationFrame`
/// throttling across Web WASM, Desktop, and Android WebView.
pub fn scroll_tracker_script(article_el_id: &str, heading_ids: &[String]) -> String {
    let el_lit = js_string_literal(article_el_id);
    let ids_json = serde_json::to_string(heading_ids).unwrap_or_else(|_| "[]".to_string());
    format!(
        r#"
        (function() {{
            const elId = {el_lit};
            const headingIds = {ids_json};
            if (window.__nbArticleScrollCleanup) {{
                try {{ window.__nbArticleScrollCleanup(); }} catch (_) {{}}
            }}
            let ticking = false;
            let lastKey = '';

            function measure() {{
                ticking = false;
                const article = document.getElementById(elId);
                if (!article) return;
                const rect = article.getBoundingClientRect();
                const viewportH = window.innerHeight || 800;
                const totalScrollable = Math.max(1, article.offsetHeight - viewportH * 0.65);
                const progressed = Math.max(0, -rect.top);
                const pct = Math.max(0, Math.min(100, Math.round((progressed / totalScrollable) * 100)));
                const compact = -rect.top > 180;

                let active = null;
                for (let i = 0; i < headingIds.length; i++) {{
                    const h = document.getElementById(headingIds[i]);
                    if (!h) continue;
                    const top = h.getBoundingClientRect().top;
                    if (top <= 130) {{
                        active = headingIds[i];
                    }} else {{
                        break;
                    }}
                }}

                const key = pct + '|' + (active || '') + '|' + (compact ? '1' : '0');
                if (key !== lastKey) {{
                    lastKey = key;
                    dioxus.send({{
                        scroll_pct: pct,
                        active_heading: active,
                        compact_header: compact
                    }});
                }}
            }}

            const onScroll = function() {{
                if (!ticking) {{
                    ticking = true;
                    window.requestAnimationFrame(measure);
                }}
            }};
            window.addEventListener('scroll', onScroll, {{ passive: true }});
            window.addEventListener('resize', onScroll, {{ passive: true }});
            window.__nbArticleScrollCleanup = function() {{
                window.removeEventListener('scroll', onScroll);
                window.removeEventListener('resize', onScroll);
            }};
            measure();
        }})();
        "#
    )
}

/// Script that smoothly scrolls the viewport to `pct` percent of `article_el_id`.
pub fn scroll_to_article_pct_script(article_el_id: &str, pct: u8) -> String {
    let el_lit = js_string_literal(article_el_id);
    let clamped = pct.min(100);
    format!(
        r#"
        (function() {{
            const article = document.getElementById({el_lit});
            if (!article) return;
            const rect = article.getBoundingClientRect();
            const articleTop = rect.top + (window.scrollY || window.pageYOffset || 0);
            const viewportH = window.innerHeight || 800;
            const totalScrollable = Math.max(1, article.offsetHeight - viewportH * 0.65);
            const targetY = Math.max(0, articleTop + totalScrollable * ({clamped} / 100));
            window.scrollTo({{ top: targetY, behavior: 'smooth' }});
        }})();
        "#
    )
}

#[component]
pub fn ArticleTocList(
    headings: Vec<ArticleHeading>,
    active_heading: Option<String>,
    #[props(default)] on_select: Option<EventHandler<()>>,
) -> Element {
    if headings.is_empty() {
        return rsx! {};
    }
    let min_level = headings.iter().map(|h| h.level).min().unwrap_or(2);

    rsx! {
        nav {
            aria_label: "Table of contents",
            class: "space-y-1",
            div { class: "text-[11px] font-bold uppercase tracking-[0.16em] text-muted-foreground pb-2 px-2",
                "On This Page"
            }
            ul { class: "space-y-0.5 border-l border-border/70",
                for heading in headings {
                    {
                        let is_active = active_heading.as_deref() == Some(heading.id.as_str());
                        let depth = heading.level.saturating_sub(min_level);
                        let indent = match depth {
                            0 => "pl-3",
                            1 => "pl-6",
                            _ => "pl-9",
                        };
                        let target_id = heading.id.clone();
                        rsx! {
                            li { key: "toc-{heading.id}",
                                button {
                                    r#type: "button",
                                    class: if is_active {
                                        "w-full text-left py-1.5 pr-2 {indent} -ml-px border-l-2 border-blue-500 text-xs font-semibold text-blue-500 transition cursor-pointer line-clamp-2"
                                    } else {
                                        "w-full text-left py-1.5 pr-2 {indent} -ml-px border-l-2 border-transparent text-xs text-muted-foreground hover:text-foreground hover:border-border transition cursor-pointer line-clamp-2"
                                    },
                                    onclick: move |_| {
                                        scroll_to_heading_id(&target_id);
                                        if let Some(cb) = on_select {
                                            cb.call(());
                                        }
                                    },
                                    "{heading.text}"
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
