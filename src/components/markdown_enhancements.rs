//! Shared cross-platform Markdown DOM enhancements (Web WASM, Desktop, Android WebView).
//!
//! Uses `document::eval` with `js_string_literal` / `serde_json` escaping so
//! Mermaid diagrams, code-block copy buttons, heading jumps, highlight pulses,
//! inline mention hydration, and delegated click interactions work identically
//! across all Dioxus targets.

use crate::platform::editor_dom::js_string_literal;
use dioxus::prelude::document;
use serde::{Deserialize, Serialize};

/// Events dispatched back from delegated clicks inside a rendered Markdown root.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum ArticleDomInteraction {
    ImageClick(usize),
    HighlightClick(String),
    InternalLink(String),
    HeadingAnchor(String),
}

/// Initialize Mermaid diagrams (lazy-loaded with SRI, light/dark aware) and
/// inject copy buttons onto `<pre><code>` blocks inside `root_id`.
pub fn enhance_markdown_dom(root_id: &str) {
    let root_lit = js_string_literal(root_id);
    let script = format!(
        r#"
        (function() {{
            const root = document.getElementById({root_lit});
            if (!root) return;

            // 1. Copy buttons on code blocks (excluding mermaid divs).
            root.querySelectorAll('pre:not([data-nb-copy-ready])').forEach(function(pre) {{
                const code = pre.querySelector('code');
                if (!code) return;
                pre.setAttribute('data-nb-copy-ready', 'true');
                pre.style.position = 'relative';
                const btn = document.createElement('button');
                btn.type = 'button';
                btn.setAttribute('aria-label', 'Copy code');
                btn.style.cssText = 'position:absolute;top:8px;right:8px;padding:4px 8px;border-radius:6px;border:1px solid hsl(var(--border));background:hsl(var(--card) / 0.9);color:hsl(var(--muted-foreground));cursor:pointer;font-size:11px;font-weight:500;display:inline-flex;align-items:center;gap:4px;opacity:0.75;transition:opacity 150ms ease,color 150ms ease;z-index:2;backdrop-filter:blur(6px);';
                const copyLabel = 'Copy';
                btn.textContent = copyLabel;
                btn.addEventListener('click', function(ev) {{
                    ev.stopPropagation();
                    const text = code.innerText || code.textContent || '';
                    if (navigator.clipboard && navigator.clipboard.writeText) {{
                        navigator.clipboard.writeText(text).then(function() {{
                            btn.textContent = 'Copied';
                            btn.style.color = '#10b981';
                            setTimeout(function() {{
                                btn.textContent = copyLabel;
                                btn.style.color = 'hsl(var(--muted-foreground))';
                            }}, 1800);
                        }}).catch(function() {{}});
                    }}
                }});
                pre.addEventListener('mouseenter', function() {{ btn.style.opacity = '1'; }});
                pre.addEventListener('mouseleave', function() {{ btn.style.opacity = '0.75'; }});
                pre.appendChild(btn);
            }});

            // 2. Lazy-load Mermaid only if unprocessed diagrams exist.
            const mermaidDivs = root.querySelectorAll('div.mermaid:not([data-processed])');
            if (mermaidDivs.length === 0) return;

            const isDark = document.documentElement.classList.contains('dark');
            const mermaidTheme = isDark ? 'dark' : 'neutral';

            function runNodes(nodes) {{
                if (!window.mermaid || nodes.length === 0) return;
                try {{
                    window.mermaid.run({{ nodes: nodes }}).then(function() {{
                        nodes.forEach(function(el) {{ el.setAttribute('data-processed', 'true'); }});
                    }}).catch(function() {{}});
                }} catch (_) {{}}
            }}

            if (window.mermaid) {{
                runNodes(Array.from(mermaidDivs));
                return;
            }}

            if (window.__mermaidLoaderStatus === 'loading') {{
                window.__mermaidPendingRoots = window.__mermaidPendingRoots || new Set();
                window.__mermaidPendingRoots.add({root_lit});
                return;
            }}
            if (window.__mermaidLoaderStatus === 'loaded') return;
            window.__mermaidLoaderStatus = 'loading';
            window.__mermaidPendingRoots = new Set([{root_lit}]);

            const script = document.createElement('script');
            script.src = 'https://cdn.jsdelivr.net/npm/mermaid@10.9.8/dist/mermaid.min.js';
            script.crossOrigin = 'anonymous';
            script.integrity = 'sha384-N3QqR/7q+xm3BGX+CBbNI8AUmRRqcsDzToy+0z1NLDI0QmTKW8zvwLvqulJgk3dP';
            script.onload = function() {{
                window.__mermaidLoaderStatus = 'loaded';
                try {{
                    window.mermaid.initialize({{
                        startOnLoad: false,
                        theme: mermaidTheme,
                        securityLevel: 'strict'
                    }});
                    const allNodes = [];
                    (window.__mermaidPendingRoots || []).forEach(function(rid) {{
                        const r = document.getElementById(rid);
                        if (r) {{
                            r.querySelectorAll('div.mermaid:not([data-processed])').forEach(function(d) {{
                                allNodes.push(d);
                            }});
                        }}
                    }});
                    runNodes(allNodes);
                    if (window.__mermaidPendingRoots) window.__mermaidPendingRoots.clear();
                }} catch (_) {{}}
            }};
            script.onerror = function() {{ window.__mermaidLoaderStatus = 'error'; }};
            document.head.appendChild(script);
        }})();
        "#
    );
    let _ = document::eval(&script);
}

/// Update rendered `.nostr-inline-mention` labels once author profiles resolve in cache.
pub fn hydrate_inline_mentions(root_id: &str, labels: &[(String, String)]) {
    if labels.is_empty() {
        return;
    }
    let root_lit = js_string_literal(root_id);
    let Ok(labels_json) = serde_json::to_string(labels) else {
        return;
    };
    let script = format!(
        r#"
        (function() {{
            const root = document.getElementById({root_lit});
            if (!root) return;
            const pairs = {labels_json};
            const map = new Map(pairs);
            root.querySelectorAll('a.nostr-inline-mention[data-nostr-uri]').forEach(function(el) {{
                const uri = el.getAttribute('data-nostr-uri');
                if (uri && map.has(uri)) {{
                    el.textContent = map.get(uri);
                }}
            }});
        }})();
        "#
    );
    let _ = document::eval(&script);
}

/// Smoothly scroll to a heading element by its sanitized DOM ID.
pub fn scroll_to_heading_id(heading_id: &str) {
    let id_lit = js_string_literal(heading_id);
    let script = format!(
        r#"
        (function() {{
            const el = document.getElementById({id_lit});
            if (el && el.scrollIntoView) {{
                el.scrollIntoView({{ behavior: 'smooth', block: 'start' }});
            }}
        }})();
        "#
    );
    let _ = document::eval(&script);
}

/// Scroll to an inline NIP-84 `<mark data-hl-id="...">` inside `root_id` and briefly pulse it.
pub fn pulse_highlight_element(root_id: &str, hl_id: &str) {
    let root_lit = js_string_literal(root_id);
    let hl_lit = js_string_literal(hl_id);
    let script = format!(
        r#"
        (function() {{
            const root = document.getElementById({root_lit});
            if (!root) return;
            const targetId = {hl_lit};
            const marks = root.querySelectorAll('mark[data-hl-id]');
            for (const m of marks) {{
                if (m.getAttribute('data-hl-id') === targetId) {{
                    m.scrollIntoView({{ behavior: 'smooth', block: 'center' }});
                    m.classList.add('nb-hl-pulse');
                    setTimeout(function() {{ m.classList.remove('nb-hl-pulse'); }}, 1800);
                    break;
                }}
            }}
        }})();
        "#
    );
    let _ = document::eval(&script);
}

/// Build the `document::eval` script that binds one delegated click listener on `root_id`
/// and streams [`ArticleDomInteraction`] messages back via `dioxus.send(...)`.
pub fn interaction_listener_script(root_id: &str) -> String {
    let root_lit = js_string_literal(root_id);
    format!(
        r#"
        (function() {{
            const root = document.getElementById({root_lit});
            if (!root) return;
            if (root.__nbArticleClickHandler) {{
                root.removeEventListener('click', root.__nbArticleClickHandler);
            }}
            const handler = function(ev) {{
                const target = ev.target;
                if (!target || !target.closest) return;

                // 1. Highlight mark click
                const mark = target.closest('mark[data-hl-id]');
                if (mark && root.contains(mark)) {{
                    const hlId = mark.getAttribute('data-hl-id');
                    if (hlId) {{
                        dioxus.send({{ kind: 'highlight_click', value: hlId }});
                    }}
                    return;
                }}

                // 2. Article image click -> lightbox
                const img = target.closest('img[data-article-img]');
                if (img && root.contains(img)) {{
                    const idx = parseInt(img.getAttribute('data-article-img') || '', 10);
                    if (!Number.isNaN(idx)) {{
                        ev.preventDefault();
                        dioxus.send({{ kind: 'image_click', value: idx }});
                    }}
                    return;
                }}

                // 3. Anchor clicks (heading anchor, hash jump, or internal app route)
                const anchor = target.closest('a[href]');
                if (anchor && root.contains(anchor)) {{
                    const href = anchor.getAttribute('href') || '';
                    if (href.startsWith('#') && href.length > 1) {{
                        ev.preventDefault();
                        dioxus.send({{ kind: 'heading_anchor', value: href.slice(1) }});
                        return;
                    }}
                    if (href.startsWith('/') && !href.startsWith('//')) {{
                        if (ev.metaKey || ev.ctrlKey || ev.shiftKey || ev.altKey) return;
                        ev.preventDefault();
                        dioxus.send({{ kind: 'internal_link', value: href }});
                    }}
                }}
            }};
            root.__nbArticleClickHandler = handler;
            root.addEventListener('click', handler);
        }})();
        "#
    )
}
