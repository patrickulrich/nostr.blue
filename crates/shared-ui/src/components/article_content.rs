use crate::components::markdown_enhancements::{
    enhance_markdown_dom, hydrate_inline_mentions, interaction_listener_script,
    scroll_to_heading_id, ArticleDomInteraction,
};
use crate::embed_registry::NostrUriRenderer;
use crate::components::SensitiveGuard;
use crate::stores::media::{open_lightbox, LightboxImage};
use crate::stores::profiles;
use crate::utils::markdown::{
    block_embed_marker, render_article_document, ArticleHeading, ArticleHighlightSpan,
    ArticleRenderOptions,
};
use nostrblue_protocol::nips_registry::registry::SpecType;
use nostrblue_protocol::nips_registry::spec_links::rewrite_spec_link_html;
use nostrblue_ui::use_stale_guard;
use dioxus::prelude::*;
use nostr::nips::nip19::{FromBech32, Nip19};
use std::sync::atomic::{AtomicU64, Ordering};

static ARTICLE_CONTENT_ID_SEQ: AtomicU64 = AtomicU64::new(1);

enum ContentSegment {
    Html(String),
    BlockEmbed(usize),
}

fn split_html_on_block_markers(html: &str, embed_count: usize) -> Vec<ContentSegment> {
    let mut segments = Vec::new();
    let mut remaining = html;
    for idx in 0..embed_count {
        let marker = block_embed_marker(idx);
        if let Some(pos) = remaining.find(&marker) {
            if pos > 0 {
                segments.push(ContentSegment::Html(remaining[..pos].to_string()));
            }
            segments.push(ContentSegment::BlockEmbed(idx));
            remaining = &remaining[pos + marker.len()..];
        }
    }
    if !remaining.is_empty() {
        segments.push(ContentSegment::Html(remaining.to_string()));
    }
    segments
}

fn pubkey_hex_from_nostr_uri(uri: &str) -> Option<String> {
    let stripped = uri
        .strip_prefix("nostr:")
        .or_else(|| uri.strip_prefix("NOSTR:"))
        .or_else(|| uri.strip_prefix("Nostr:"))
        .unwrap_or(uri);
    match Nip19::from_bech32(stripped).ok()? {
        Nip19::Pubkey(pk) => Some(pk.to_hex()),
        Nip19::Profile(p) => Some(p.public_key.to_hex()),
        _ => None,
    }
}

#[component]
pub fn ArticleContent(
    content: String,
    #[props(default)] content_warning: Option<Option<String>>,
    /// When set, cross-spec `.md` links in the rendered content are rewritten:
    /// supported specs -> in-app `/nips/<route_id>`, unsupported -> upstream URL
    /// in a new tab. Used by the `/nips` detail page.
    #[props(default)]
    spec_source: Option<SpecType>,
    /// Optional NIP-23 title tag; when provided, strips a duplicate opening `# Title` / `## Title`.
    #[props(default)]
    title: Option<String>,
    /// Optional NIP-84 highlights to render inline inside prose text nodes (sanitized by `ammonia`).
    #[props(default)]
    highlights: Vec<ArticleHighlightSpan>,
    /// Additional classes applied to the `.nb-article-prose` container (font family, drop cap, etc.).
    #[props(default)]
    prose_class: Option<String>,
    /// Optional inline CSS variables string (`--article-size: ...; --article-leading: ...`).
    #[props(default)]
    prose_style: Option<String>,
    /// Optional explicit DOM ID for the article content container (used by readers for selection/pulse).
    #[props(default)]
    container_id: Option<String>,
    /// Optional author pubkey hex for Blossom failover inside image lightbox.
    #[props(default)]
    author_pubkey: Option<String>,
    /// Callback invoked whenever the parsed heading list updates (for Table of Contents).
    #[props(default)]
    on_headings_ready: Option<EventHandler<Vec<ArticleHeading>>>,
    /// Callback invoked when the reader clicks an inline `<mark data-hl-id>` highlight.
    #[props(default)]
    on_highlight_click: Option<EventHandler<String>>,
) -> Element {
    let nav = use_navigator();
    let root_id = use_hook(|| {
        container_id.clone().unwrap_or_else(|| {
            format!(
                "nb-article-content-{}",
                ARTICLE_CONTENT_ID_SEQ.fetch_add(1, Ordering::Relaxed)
            )
        })
    });

    // Memoize parsing & sanitization so unrelated viewer state changes never re-run pulldown-cmark + ammonia.
    let rendered = use_memo(use_reactive!(
        |content, title, highlights, spec_source| {
            let mut doc = render_article_document(
                &content,
                &ArticleRenderOptions {
                    title: title.as_deref(),
                    highlights: &highlights,
                    allow_images: true,
                },
            );
            if let Some(source) = spec_source {
                doc.html = rewrite_spec_link_html(&doc.html, source);
            }
            doc
        }
    ));

    // Notify parent of extracted headings whenever they change.
    let headings_cb = on_headings_ready;
    use_effect(move || {
        let headings = rendered.read().headings.clone();
        if let Some(cb) = headings_cb {
            cb.call(headings);
        }
    });

    // Queue profile fetches for inline npub/nprofile mentions and hydrate resolved labels reactively.
    let root_id_mentions = root_id.clone();
    use_effect(move || {
        let uris = rendered.read().inline_uris.clone();
        if uris.is_empty() {
            return;
        }
        let mut resolved_labels: Vec<(String, String)> = Vec::new();
        for uri in uris {
            if let Some(pk_hex) = pubkey_hex_from_nostr_uri(&uri) {
                if let Some(profile) = profiles::get_cached_profile_tracked(&pk_hex) {
                    let best_name = profile
                        .display_name
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .or_else(|| {
                            profile
                                .name
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                        });
                    if let Some(name) = best_name {
                        resolved_labels.push((uri, format!("@{name}")));
                    }
                } else {
                    profiles::queue_profile_request(pk_hex);
                }
            }
        }
        if !resolved_labels.is_empty() {
            let rid = root_id_mentions.clone();
            spawn(async move {
                crate::platform::timer::sleep_ms(30).await;
                hydrate_inline_mentions(&rid, &resolved_labels);
            });
        }
    });

    // Enhance rendered DOM (Mermaid diagrams + copyable code blocks) whenever HTML updates.
    let root_id_enhance = root_id.clone();
    use_effect(move || {
        let _html_len = rendered.read().html.len();
        let rid = root_id_enhance.clone();
        spawn(async move {
            crate::platform::timer::sleep_ms(60).await;
            enhance_markdown_dom(&rid);
        });
    });

    // Cross-platform delegated click listener for images -> Lightbox, highlights, headings, and SPA links.
    let root_id_clicks = root_id.clone();
    let author_pk_clicks = author_pubkey.clone();
    let hl_click_cb = on_highlight_click;
    let click_guard = use_stale_guard();
    let click_task = use_hook(|| std::rc::Rc::new(std::cell::RefCell::new(None::<dioxus::core::Task>)));
    let click_task_eff = click_task.clone();
    use_effect(move || {
        let _html_len = rendered.read().html.len();
        if let Some(prev) = click_task_eff.borrow_mut().take() {
            prev.cancel();
        }
        let token = click_guard.bump();
        let rid = root_id_clicks.clone();
        let author_pk = author_pk_clicks.clone();
        let task = spawn(async move {
            crate::platform::timer::sleep_ms(40).await;
            if click_guard.is_stale(token) {
                return;
            }
            let mut eval = document::eval(&interaction_listener_script(&rid));
            while let Ok(interaction) = eval.recv::<ArticleDomInteraction>().await {
                if click_guard.is_stale(token) {
                    break;
                }
                match interaction {
                    ArticleDomInteraction::ImageClick(idx) => {
                        let imgs: Vec<LightboxImage> = rendered
                            .peek()
                            .images
                            .iter()
                            .map(|img| {
                                let mut lb = LightboxImage::simple(
                                    img.src.clone(),
                                    img.title
                                        .clone()
                                        .or_else(|| (!img.alt.is_empty()).then(|| img.alt.clone())),
                                );
                                lb.author_pubkey = author_pk.clone();
                                lb
                            })
                            .collect();
                        if !imgs.is_empty() {
                            open_lightbox(imgs, idx);
                        }
                    }
                    ArticleDomInteraction::HighlightClick(hl_id) => {
                        if let Some(cb) = hl_click_cb {
                            cb.call(hl_id);
                        }
                    }
                    ArticleDomInteraction::HeadingAnchor(heading_id) => {
                        scroll_to_heading_id(&heading_id);
                    }
                    ArticleDomInteraction::InternalLink(href) => {
                        let _ = nav.push(href);
                    }
                }
            }
        });
        *click_task_eff.borrow_mut() = Some(task);
    });

    let root_id_drop = root_id.clone();
    let click_task_drop = click_task.clone();
    use_drop(move || {
        if let Some(prev) = click_task_drop.borrow_mut().take() {
            prev.cancel();
        }
        let root_id_js =
            serde_json::to_string(&root_id_drop).unwrap_or_else(|_| "\"\"".to_string());
        let _ = document::eval(&format!(
            "(function(){{ const r = document.getElementById({root_id_js}); if (r && r.__nbArticleClickHandler) {{ r.removeEventListener('click', r.__nbArticleClickHandler); delete r.__nbArticleClickHandler; }} }})();"
        ));
    });

    let doc = rendered.read();
    let segments = split_html_on_block_markers(&doc.html, doc.block_embeds.len());
    let extra_class = prose_class.as_deref().unwrap_or("nb-font-editorial");
    let combined_prose_class = format!("article-content nb-article-prose {extra_class}");
    let style_attr = prose_style.clone().unwrap_or_default();

    let body = rsx! {
        div {
            id: "{root_id}",
            class: "space-y-4",
            for (seg_idx, segment) in segments.into_iter().enumerate() {
                match segment {
                    ContentSegment::Html(html) => {
                        let key = format!("html-{seg_idx}");
                        rsx! {
                            div {
                                key: "{key}",
                                class: "{combined_prose_class}",
                                style: "{style_attr}",
                                dangerous_inner_html: "{html}",
                            }
                        }
                    }
                    ContentSegment::BlockEmbed(idx) => {
                        let uri = doc.block_embeds[idx].clone();
                        let key = format!("nostr-block-{idx}");
                        rsx! {
                            div {
                                key: "{key}",
                                class: "my-6 not-prose",
                                NostrUriRenderer { uri }
                            }
                        }
                    }
                }
            }
        }
    };

    rsx! {
        SensitiveGuard {
            reason: content_warning,
            {body}
        }
    }
}
