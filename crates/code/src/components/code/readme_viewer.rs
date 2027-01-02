//! README & Code Markdown Viewer Component
//!
//! Renders repository READMEs, issues, PR descriptions, discussions, comments,
//! and release notes using `pulldown-cmark` + `ammonia` (`render_markdown`).
//! Zero external CDN requests (no third-party Mermaid script loads), relative
//! image URL resolution against forge raw mirrors, and touch-friendly code copy.
use crate::components::icons;
use crate::utils::markdown::{render_markdown, render_markdown_with_image_base};
use crate::utils::nip34::Repository;
use dioxus::prelude::*;
use std::sync::atomic::{AtomicU32, Ordering};
#[cfg(feature = "web")]
use wasm_bindgen::prelude::*;

static COUNTER: AtomicU32 = AtomicU32::new(0);

#[cfg(feature = "web")]
#[wasm_bindgen(inline_js = r#"
export function injectCodeBlockCopyButtons(rootId) {
    const root = rootId ? document.getElementById(rootId) : document;
    if (!root) return;
    const isCoarse = window.matchMedia && window.matchMedia('(pointer: coarse)').matches;
    root.querySelectorAll('pre:not([data-copy-injected])').forEach(pre => {
        const code = pre.querySelector('code');
        if (!code) return;
        pre.setAttribute('data-copy-injected', 'true');
        pre.style.position = 'relative';
        const btn = document.createElement('button');
        btn.type = 'button';
        btn.className = 'code-copy-btn';
        btn.setAttribute('aria-label', 'Copy code');
        btn.setAttribute('tabindex', '0');
        btn.style.cssText = 'position:absolute;top:8px;right:8px;padding:5px 8px;border-radius:8px;border:1px solid hsl(var(--border));background:hsl(var(--card) / 0.9);color:hsl(var(--foreground));cursor:pointer;opacity:' + (isCoarse ? '0.85' : '0') + ';transition:opacity 0.18s;font-size:12px;display:flex;align-items:center;gap:4px;backdrop-filter:blur(6px);z-index:1';
        const copySvg = '<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><rect x="9" y="9" width="13" height="13" rx="2"/><path d="M5 15H4a2 2 0 01-2-2V4a2 2 0 012-2h9a2 2 0 012 2v1"/></svg>';
        const successSvg = '<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><polyline points="20 6 9 17 4 12"/></svg>';
        const errorSvg = '<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><circle cx="12" cy="12" r="10"/><line x1="15" y1="9" x2="9" y2="15"/><line x1="9" y1="9" x2="15" y2="15"/></svg>';
        btn.innerHTML = copySvg;
        const doCopy = (e) => {
            e.stopPropagation();
            (navigator.clipboard ? navigator.clipboard.writeText(code.innerText) : Promise.reject()).then(() => {
                btn.innerHTML = successSvg;
                btn.style.color = '#22c55e';
                setTimeout(() => { btn.innerHTML = copySvg; btn.style.color = 'hsl(var(--foreground))'; }, 2000);
            }).catch(() => {
                btn.innerHTML = errorSvg;
                btn.style.color = '#ef4444';
                setTimeout(() => { btn.innerHTML = copySvg; btn.style.color = 'hsl(var(--foreground))'; }, 2000);
            });
        };
        btn.addEventListener('click', doCopy);
        btn.addEventListener('keydown', (e) => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); doCopy(e); } });
        if (!isCoarse) {
            pre.addEventListener('mouseenter', () => btn.style.opacity = '1');
            pre.addEventListener('mouseleave', () => btn.style.opacity = '0');
            pre.addEventListener('focusin', () => btn.style.opacity = '1');
            pre.addEventListener('focusout', () => btn.style.opacity = '0');
        }
        pre.appendChild(btn);
    });
}
"#)]
extern "C" {
    fn injectCodeBlockCopyButtons(root_id: &str);
}

fn encode_path_segments(path: &str) -> Option<String> {
    let mut encoded = Vec::new();
    for seg in path.split('/').filter(|s| !s.is_empty()) {
        if seg == "."
            || seg == ".."
            || seg.bytes().any(|b| {
                b.is_ascii_control()
                    || b.is_ascii_whitespace()
                    || matches!(b, b'"' | b'\'' | b'<' | b'>' | b'\\' | b'?' | b'#')
            })
        {
            return None;
        }
        encoded.push(urlencoding::encode(seg).into_owned());
    }
    if encoded.is_empty() {
        None
    } else {
        Some(encoded.join("/"))
    }
}

/// Derive a raw file base URL (e.g. `https://raw.githubusercontent.com/owner/repo/main/`)
/// so relative README image links (`./assets/screenshot.png`) render properly.
fn raw_base_url_for_repo(repo: &Repository, git_ref: &str) -> Option<String> {
    let raw_branch = if git_ref.trim().is_empty() || git_ref == "HEAD" {
        "main"
    } else {
        git_ref.trim()
    };
    let branch = encode_path_segments(raw_branch)?;
    for raw in repo.clone.iter().chain(repo.web.iter()) {
        if let Some((owner, name)) = crate::services::git_hosting::file_fetcher::parse_github_url(raw) {
            let owner = encode_path_segments(&owner)?;
            let name = encode_path_segments(&name)?;
            return Some(format!(
                "https://raw.githubusercontent.com/{owner}/{name}/{branch}/"
            ));
        }
        if let Some(proj) = crate::services::git_hosting::file_fetcher::parse_gitlab_project_path(raw) {
            let proj = encode_path_segments(&proj)?;
            return Some(format!("https://gitlab.com/{proj}/-/raw/{branch}/"));
        }
        if let Some((owner, name)) = crate::services::git_hosting::file_fetcher::parse_codeberg_url(raw) {
            let owner = encode_path_segments(&owner)?;
            let name = encode_path_segments(&name)?;
            return Some(format!(
                "https://codeberg.org/{owner}/{name}/raw/branch/{branch}/"
            ));
        }
    }
    None
}

/// README viewer with loading/error states, relative image resolution, and copy buttons.
#[component]
pub fn ReadmeViewer(
    #[props(default = None)] content: Option<String>,
    #[props(default = false)] loading: bool,
    #[props(default = None)] error: Option<String>,
    #[props(default = "README.md".to_string())] filename: String,
    #[props(default = None)] repo: Option<Repository>,
    #[props(default = "HEAD".to_string())] git_ref: String,
) -> Element {
    let viewer_id =
        use_hook(|| format!("readme-viewer-{}", COUNTER.fetch_add(1, Ordering::Relaxed)));
    #[allow(unused_variables)]
    let viewer_id_for_effect = viewer_id.clone();
    use_effect(use_reactive((&content, &loading, &error), {
        move |(content, loading, error)| {
            if content.is_some() && !loading && error.is_none() {
                #[cfg(feature = "web")]
                {
                    let viewer_id = viewer_id_for_effect.clone();
                    spawn(async move {
                        crate::platform::timer::sleep_ms(80).await;
                        injectCodeBlockCopyButtons(&viewer_id);
                    });
                }
            }
        }
    }));

    let rendered_html = content.as_ref().map(|md| {
        let base = repo
            .as_ref()
            .and_then(|r| raw_base_url_for_repo(r, &git_ref));
        render_markdown_with_image_base(md, base.as_deref())
    });

    rsx! {
        div { class: "rounded-2xl bg-card border border-border/60 shadow-xs overflow-hidden",
            div { class: "flex items-center gap-2 px-4 py-3 bg-muted/40 border-b border-border/60",
                icons::FileIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                span { class: "text-sm font-medium", "{filename}" }
            }
            div { class: "p-5 sm:p-6",
                if loading {
                    ReadmeSkeleton {}
                } else if let Some(err) = error {
                    div { class: "text-center py-8 text-muted-foreground",
                        icons::InfoCircleIcon { class: "w-12 h-12 mx-auto mb-3 text-muted-foreground/50".to_string() }
                        p { class: "text-sm", "{err}" }
                    }
                } else if let Some(html) = rendered_html {
                    if content.as_deref().unwrap_or("").trim().is_empty() {
                        div { class: "text-center py-8 text-muted-foreground",
                            icons::FileTextIcon { class: "w-12 h-12 mx-auto mb-3 text-muted-foreground/50".to_string() }
                            p { class: "text-sm", "README is empty" }
                        }
                    } else {
                        div {
                            id: "{viewer_id}",
                            class: "prose prose-neutral dark:prose-invert max-w-none prose-headings:font-semibold prose-headings:text-foreground prose-a:text-primary prose-a:no-underline hover:prose-a:underline prose-code:bg-muted prose-code:px-1 prose-code:py-0.5 prose-code:rounded prose-code:before:content-[''] prose-code:after:content-[''] prose-pre:bg-muted prose-pre:border prose-pre:border-border prose-img:rounded-lg prose-img:inline-block prose-hr:border-border",
                            dangerous_inner_html: "{html}",
                        }
                    }
                } else {
                    NoReadme {}
                }
            }
        }
    }
}

/// Skeleton loader for README.
#[component]
pub fn ReadmeSkeleton() -> Element {
    rsx! {
        div { class: "animate-pulse space-y-4",
            div { class: "h-8 bg-muted rounded w-1/3" }
            div { class: "space-y-2",
                div { class: "h-4 bg-muted rounded w-full" }
                div { class: "h-4 bg-muted rounded w-5/6" }
                div { class: "h-4 bg-muted rounded w-4/6" }
            }
            div { class: "h-6 bg-muted rounded w-1/4 mt-6" }
            div { class: "space-y-2",
                div { class: "h-4 bg-muted rounded w-full" }
                div { class: "h-4 bg-muted rounded w-5/6" }
            }
            div { class: "h-24 bg-muted rounded mt-4" }
        }
    }
}

#[component]
fn NoReadme() -> Element {
    rsx! {
        div { class: "text-center py-12",
            div { class: "w-14 h-14 mx-auto mb-3 rounded-full nb-orb-surface flex items-center justify-center",
                icons::BookClosedIcon { class: "w-7 h-7 text-muted-foreground".to_string() }
            }
            h3 { class: "text-base font-semibold text-foreground mb-1", "No README found" }
            p { class: "text-sm text-muted-foreground",
                "Add a README.md file to help others understand this repository."
            }
        }
    }
}

/// Sanitized Markdown prose renderer for code issues, PRs, discussions, comments,
/// and release notes. Confines `dangerous_inner_html` to this reviewed module
/// (`pulldown-cmark` + `ammonia` via `render_markdown`).
#[component]
pub fn CodeMarkdownBody(
    content: String,
    #[props(default = "prose prose-sm max-w-none dark:prose-invert prose-a:text-primary prose-code:bg-muted prose-code:px-1 prose-code:py-0.5 prose-code:rounded prose-pre:bg-muted prose-pre:border prose-pre:border-border".to_string())]
    class: String,
) -> Element {
    let html = use_memo(use_reactive(&content, |md| render_markdown(&md)));
    rsx! {
        div {
            class: "{class}",
            dangerous_inner_html: "{html}",
        }
    }
}
