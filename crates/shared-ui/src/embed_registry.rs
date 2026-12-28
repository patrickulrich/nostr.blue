//! Decoupled runtime embed registry (`NostrEntityEmbedRegistry`) and
//! `RichContent` port for `nostrblue-shared-ui`.
//!
//! Breaks the circular dependency where `RichContent` / `NaddrMentionRenderer`
//! previously imported 8 vertical crates statically (pulling all 8 verticals
//! into `Home` / `NoteCard` and blocking Phase 3 `wasm-split` isolation).
//!
//! Each vertical crate registers its rich card renderer(s) with this registry
//! on startup/mount. Any unregistered kind gracefully falls back to
//! [`render_generic_nostr_preview_card`], displaying event metadata (`title`,
//! `summary`, `image`) with a 1-click link via `nostrblue_core::route_paths`.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use dioxus::prelude::*;
use nostr::event::{Event, Tag};
use nostrblue_core::route_paths;

/// Arguments passed to a registered addressable (`naddr`) embed renderer.
#[derive(Clone, Debug, PartialEq)]
pub struct NaddrEmbedProps {
    pub event: Event,
    pub naddr: String,
    pub depth: u8,
}

/// Arguments passed to a registered regular (`note`/`nevent`) embed renderer.
#[derive(Clone, Debug, PartialEq)]
pub struct EventEmbedProps {
    pub event: Event,
    pub note_id: String,
    pub depth: u8,
}

/// Props for the shared [`RichContent`] component so vertical crates can
/// render rich Nostr text without depending upward on root `nostrblue`.
#[derive(Props, Clone, PartialEq)]
pub struct RichContentProps {
    pub content: String,
    #[props(default)]
    pub tags: Vec<Tag>,
    #[props(default = false)]
    pub collapsible: bool,
    #[props(default = false)]
    pub interactive_media: bool,
    #[props(default)]
    pub author_pubkey: Option<String>,
    #[props(default = 0)]
    pub quote_depth: u8,
    #[props(default)]
    pub ancestor_event_ids: Vec<String>,
}

type NaddrEmbedRenderer = fn(NaddrEmbedProps) -> Element;
type EventEmbedRenderer = fn(EventEmbedProps) -> Element;
type TokenEmbedRenderer = fn(String) -> Element;
type NostrBlueUrlRenderer = fn(String) -> Option<Element>;
type RichContentRenderer = fn(RichContentProps) -> Element;
type NostrUriEmbedRenderer = fn(String) -> Element;

static NADDR_EMBED_REGISTRY: LazyLock<Mutex<HashMap<u16, NaddrEmbedRenderer>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static EVENT_EMBED_REGISTRY: LazyLock<Mutex<HashMap<u16, EventEmbedRenderer>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static CASHU_TOKEN_RENDERER: LazyLock<Mutex<Option<TokenEmbedRenderer>>> =
    LazyLock::new(|| Mutex::new(None));
static SCRUPLE_TOKEN_RENDERER: LazyLock<Mutex<Option<TokenEmbedRenderer>>> =
    LazyLock::new(|| Mutex::new(None));
static CLINK_OFFER_RENDERER: LazyLock<Mutex<Option<TokenEmbedRenderer>>> =
    LazyLock::new(|| Mutex::new(None));
static NOSTR_BLUE_URL_RENDERERS: LazyLock<Mutex<Vec<(&'static str, NostrBlueUrlRenderer)>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));
static RICH_CONTENT_RENDERER: LazyLock<Mutex<Option<RichContentRenderer>>> =
    LazyLock::new(|| Mutex::new(None));
static NOSTR_URI_RENDERER: LazyLock<Mutex<Option<NostrUriEmbedRenderer>>> =
    LazyLock::new(|| Mutex::new(None));

/// Register a custom card renderer for an addressable Nostr event `kind`.
pub fn register_naddr_embed(kind: u16, renderer: NaddrEmbedRenderer) {
    NADDR_EMBED_REGISTRY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(kind, renderer);
}

/// Render an addressable event via a registered vertical embed renderer, or
/// fall back to [`render_generic_nostr_preview_card`].
pub fn render_naddr_embed(props: NaddrEmbedProps) -> Element {
    let renderer = NADDR_EMBED_REGISTRY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&props.event.kind.as_u16())
        .copied();
    match renderer {
        Some(f) => f(props),
        None => render_generic_nostr_preview_card(&props.event, &props.naddr),
    }
}

/// Look up whether a vertical has registered an addressable embed renderer for `kind`.
pub fn try_render_naddr_embed(props: NaddrEmbedProps) -> Option<Element> {
    let renderer = NADDR_EMBED_REGISTRY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&props.event.kind.as_u16())
        .copied();
    renderer.map(|f| f(props))
}

/// Register a custom card renderer for a regular Nostr event `kind`.
pub fn register_event_embed(kind: u16, renderer: EventEmbedRenderer) {
    EVENT_EMBED_REGISTRY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(kind, renderer);
}

/// Try rendering a regular event via a registered vertical embed renderer.
pub fn try_render_event_embed(props: EventEmbedProps) -> Option<Element> {
    let renderer = EVENT_EMBED_REGISTRY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&props.event.kind.as_u16())
        .copied();
    renderer.map(|f| f(props))
}

/// Register the inline Cashu token card renderer (registered by `wallets-ui`).
pub fn register_cashu_token_renderer(renderer: TokenEmbedRenderer) {
    *CASHU_TOKEN_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(renderer);
}

pub fn render_cashu_token_card(token: String) -> Option<Element> {
    let f = *CASHU_TOKEN_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    f.map(|cb| cb(token))
}

/// Register the inline Scruple eCash token card renderer (registered by `wallets-ui`).
pub fn register_scruple_token_renderer(renderer: TokenEmbedRenderer) {
    *SCRUPLE_TOKEN_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(renderer);
}

pub fn render_scruple_token_card(token: String) -> Option<Element> {
    let f = *SCRUPLE_TOKEN_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    f.map(|cb| cb(token))
}

/// Register the inline CLINK Offer (`noffer1…`) card renderer (registered by `wallets-ui`).
pub fn register_clink_offer_renderer(renderer: TokenEmbedRenderer) {
    *CLINK_OFFER_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(renderer);
}

pub fn render_clink_offer_card(offer_bech32: String) -> Option<Element> {
    let f = *CLINK_OFFER_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    f.map(|cb| cb(offer_bech32))
}

/// Register an internal `nostr.blue/<prefix>` URL preview renderer.
pub fn register_nostr_blue_url_renderer(prefix: &'static str, renderer: NostrBlueUrlRenderer) {
    let mut list = NOSTR_BLUE_URL_RENDERERS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(slot) = list.iter_mut().find(|(p, _)| *p == prefix) {
        slot.1 = renderer;
    } else {
        list.push((prefix, renderer));
    }
}

pub fn try_render_nostr_blue_url(path: &str) -> Option<Element> {
    let renderers: Vec<(&'static str, NostrBlueUrlRenderer)> = NOSTR_BLUE_URL_RENDERERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    for (prefix, f) in renderers {
        if path.starts_with(prefix)
            && let Some(el) = f(path.to_string())
        {
            return Some(el);
        }
    }
    None
}

/// Register the full `RichContent` renderer implementation (wired once at boot).
pub fn register_rich_content_renderer(renderer: RichContentRenderer) {
    *RICH_CONTENT_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(renderer);
}

/// Shared `RichContent` component usable by every vertical crate without
/// importing root `nostrblue`. Dispatches to the registered full renderer,
/// falling back to clean plain text rendering if unregistered (e.g. unit tests).
#[component]
pub fn RichContent(props: RichContentProps) -> Element {
    let renderer = *RICH_CONTENT_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(f) = renderer {
        return f(props);
    }
    rsx! {
        div { class: "whitespace-pre-wrap break-words", "{props.content}" }
    }
}

/// Register the full `NostrUriRenderer` implementation (wired once at boot).
pub fn register_nostr_uri_renderer(renderer: NostrUriEmbedRenderer) {
    *NOSTR_URI_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(renderer);
}

/// Shared `NostrUriRenderer` usable by `ArticleContent` and vertical crates
/// without depending upward on root `nostrblue`.
#[component]
pub fn NostrUriRenderer(uri: String) -> Element {
    let renderer = *NOSTR_URI_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(f) = renderer {
        return f(uri);
    }
    let trimmed = uri.strip_prefix("nostr:").unwrap_or(&uri).to_string();
    let dest = route_paths::address(&trimmed);
    rsx! {
        Link {
            to: dest,
            class: "text-primary hover:underline break-all text-sm",
            "{uri}"
        }
    }
}

/// Zero-vertical generic preview card for any addressable/event Nostr mention
/// whose vertical chunk has not yet been loaded or registered.
pub fn render_generic_nostr_preview_card(event: &Event, address: &str) -> Element {
    let tag_val = |names: &[&str]| -> Option<String> {
        event.tags.iter().find_map(|t| {
            let slice = t.as_slice();
            let k = slice.first()?.as_str();
            if names.contains(&k) {
                slice
                    .get(1)
                    .map(|v| v.trim().to_string())
                    .filter(|v| !v.is_empty())
            } else {
                None
            }
        })
    };
    let title = tag_val(&["title", "name", "subject"])
        .unwrap_or_else(|| format!("Nostr Event (Kind {})", event.kind.as_u16()));
    let summary = tag_val(&["summary", "description", "about"]).or_else(|| {
        let trimmed = event.content.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.chars().take(160).collect())
        }
    });
    let image = tag_val(&["image", "thumb", "picture"])
        .filter(|u| nostrblue_protocol::is_valid_http_url(u));
    let dest = route_paths::address(address);

    rsx! {
        Link {
            to: dest,
            class: "my-2 flex items-center gap-3 rounded-xl border border-border bg-card/70 p-3 hover:bg-accent/50 transition no-underline",
            if let Some(img) = image {
                img {
                    src: "{img}",
                    alt: "{title}",
                    class: "w-14 h-14 rounded-lg object-cover shrink-0 bg-muted",
                    loading: "lazy",
                }
            }
            div { class: "min-w-0 flex-1",
                div { class: "text-sm font-semibold text-foreground truncate", "{title}" }
                if let Some(desc) = summary {
                    p { class: "text-xs text-muted-foreground line-clamp-2 mt-0.5", "{desc}" }
                }
                div { class: "text-[11px] text-muted-foreground/80 mt-1",
                    "Kind {event.kind.as_u16()} · Open"
                }
            }
        }
    }
}
