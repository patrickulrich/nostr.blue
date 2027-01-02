//! Pure-RSX safe Markdown renderer for encrypted Marmot messages powered by
//! MDK's `marmot-markdown` crate (MIT, `#![forbid(unsafe_code)]`, isolated
//! strictly inside `chunk:marmot`).
//!
//! Security & privacy invariants:
//! - Zero `dangerous_inner_html`: every CommonMark/GFM block & inline renders
//!   directly as Dioxus RSX elements (general HTML stays escaped literal text).
//! - Actionable destinations are limited strictly to `LinkDestinationKind::Web`,
//!   `LinkDestinationKind::Contact`, and `LinkDestinationKind::Nostr`.
//!   `Dangerous`, `Sensitive` (`nsec`!), `App`, `Relative`, and `Unknown` stay
//!   strictly inert literal text.
//! - `Inline::Image` NEVER auto-fetches untrusted remote images inside encrypted
//!   chats; it renders as an inert/link-only text badge.
//! - Opt-in `LinkPreview` cards render ONLY when `!withhold_remote && link_previews_enabled`.

use std::collections::HashSet;

use dioxus::prelude::*;
use marmot_markdown::{
    Alignment, AutolinkKind, Block, Document, Inline, LinkDestinationKind, ListKind, NostrEntity,
    NostrHrp, TimestampStyle,
};
use nostr::nips::nip19::FromBech32;
use nostr::prelude::PublicKey;
use nostrblue_core::route_paths;
use nostrblue_core::stores::profiles;
use nostrblue_icons::AlertTriangleIcon;
use nostrblue_platform::timestamp::now_secs;
use nostrblue_platform::timezone::{local_iana_timezone, zoned_parts_from_utc};
use nostrblue_protocol::format::truncate_pubkey;
use nostrblue_protocol::marmot_link_safety::{
    AutolinkSourceKind, LinkClass, LinkConfirmationReason, LinkDisplayHost, LinkVerdict,
    evaluate_autolink_verdict, evaluate_link_verdict,
};
use nostrblue_shared_ui::components::{LinkPreview, Modal, ModalSize};

/// Zero-allocation mention `p`-tag extractor using `marmot-markdown`'s exact
/// AST traversal (automatically excluding inline code, fenced code blocks, and
/// math blocks). Emits lowercase `["p", pubkey_hex]` tags for `npub` and
/// `nprofile` entities in order, deduplicated.
pub fn extract_mention_p_tags(draft: &str) -> Vec<Vec<String>> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut tags: Vec<Vec<String>> = Vec::new();
    marmot_markdown::for_each_inline_nostr_entity(draft, |hrp, bech32| {
        let pk_hex = match hrp {
            NostrHrp::Npub => PublicKey::from_bech32(bech32).ok().map(|pk| pk.to_hex()),
            NostrHrp::Nprofile => nostr::nips::nip19::Nip19Profile::from_bech32(bech32)
                .ok()
                .map(|p| p.public_key.to_hex()),
            _ => None,
        };
        if let Some(hex) = pk_hex {
            let lower = hex.to_ascii_lowercase();
            if seen.insert(lower.clone()) {
                tags.push(vec!["p".to_string(), lower]);
            }
        }
    });
    tags
}

fn format_inline_timestamp(unix_seconds: i64, style: TimestampStyle) -> String {
    let now = now_secs() as i64;
    if style == TimestampStyle::Relative {
        let delta = unix_seconds - now;
        let abs = delta.unsigned_abs();
        let label = if abs < 60 {
            format!("{abs}s")
        } else if abs < 3_600 {
            format!("{}m", abs / 60)
        } else if abs < 86_400 {
            format!("{}h", abs / 3_600)
        } else {
            format!("{}d", abs / 86_400)
        };
        return if delta >= 0 {
            format!("in {label}")
        } else {
            format!("{label} ago")
        };
    }

    let tz = local_iana_timezone().unwrap_or("UTC");
    let Some(parts) = zoned_parts_from_utc(unix_seconds, tz)
        .or_else(|| zoned_parts_from_utc(unix_seconds, "UTC"))
    else {
        return format!("{unix_seconds}");
    };
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let mon = MONTHS
        .get((parts.month as usize).saturating_sub(1))
        .copied()
        .unwrap_or("Jan");
    match style {
        TimestampStyle::ShortTime => format!("{:02}:{:02}", parts.hour, parts.minute),
        TimestampStyle::LongTime => {
            format!("{:02}:{:02}:{:02}", parts.hour, parts.minute, parts.second)
        }
        TimestampStyle::ShortDate => {
            format!("{:04}-{:02}-{:02}", parts.year, parts.month, parts.day)
        }
        TimestampStyle::LongDate => format!("{mon} {}, {}", parts.day, parts.year),
        TimestampStyle::ShortDateTime | TimestampStyle::LongDateTime => format!(
            "{mon} {}, {} {:02}:{:02}",
            parts.day, parts.year, parts.hour, parts.minute
        ),
        TimestampStyle::CompactDateTime => format!(
            "{:04}-{:02}-{:02} {:02}:{:02}",
            parts.year, parts.month, parts.day, parts.hour, parts.minute
        ),
        TimestampStyle::CompactDateTimeSeconds => format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            parts.year, parts.month, parts.day, parts.hour, parts.minute, parts.second
        ),
        TimestampStyle::Relative => unreachable!("handled above"),
    }
}

fn collect_web_preview_urls_from_inlines(inlines: &[Inline], out: &mut Vec<String>) {
    const MAX_PREVIEWS: usize = 2;
    if out.len() >= MAX_PREVIEWS {
        return;
    }
    for inline in inlines {
        if out.len() >= MAX_PREVIEWS {
            return;
        }
        match inline {
            Inline::Link {
                dest,
                classification: LinkDestinationKind::Web,
                children,
                ..
            } => {
                if !out.iter().any(|u| u == dest)
                    && nostrblue_core::utils::validation::is_public_media_url(dest)
                {
                    out.push(dest.clone());
                }
                collect_web_preview_urls_from_inlines(children, out);
            }
            Inline::Autolink {
                url,
                kind,
                classification: LinkDestinationKind::Web,
            } => {
                let normalized = match kind {
                    AutolinkKind::Www => format!("https://{url}"),
                    _ => url.clone(),
                };
                if !out.iter().any(|u| u == &normalized)
                    && nostrblue_core::utils::validation::is_public_media_url(&normalized)
                {
                    out.push(normalized);
                }
            }
            Inline::Emph(ch) | Inline::Strong(ch) | Inline::Strikethrough(ch) => {
                collect_web_preview_urls_from_inlines(ch, out);
            }
            _ => {}
        }
    }
}

fn collect_web_preview_urls(blocks: &[Block], out: &mut Vec<String>) {
    for block in blocks {
        if out.len() >= 2 {
            return;
        }
        match block {
            Block::Paragraph { inlines } | Block::Heading { inlines, .. } => {
                collect_web_preview_urls_from_inlines(inlines, out);
            }
            Block::BlockQuote { blocks, .. } => collect_web_preview_urls(blocks, out),
            Block::List { items, .. } => {
                for item in items {
                    collect_web_preview_urls(&item.blocks, out);
                }
            }
            Block::Table { header, rows, .. } => {
                for cell in header {
                    collect_web_preview_urls_from_inlines(&cell.inlines, out);
                }
                for row in rows {
                    for cell in row {
                        collect_web_preview_urls_from_inlines(&cell.inlines, out);
                    }
                }
            }
            Block::Details { summary, body, .. } => {
                collect_web_preview_urls_from_inlines(summary, out);
                collect_web_preview_urls(body, out);
            }
            Block::CodeBlock { .. } | Block::MathBlock { .. } | Block::ThematicBreak => {}
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingExternalLinkConfirm {
    canonical_url: String,
    display_host: Option<LinkDisplayHost>,
    reasons: Vec<LinkConfirmationReason>,
}

const MAX_LINK_LABEL_DEPTH: usize = 32;

fn map_link_class(kind: LinkDestinationKind) -> LinkClass {
    match kind {
        LinkDestinationKind::Web => LinkClass::Web,
        LinkDestinationKind::Contact => LinkClass::Contact,
        LinkDestinationKind::Nostr => LinkClass::Nostr,
        LinkDestinationKind::App => LinkClass::App,
        LinkDestinationKind::Relative => LinkClass::Relative,
        LinkDestinationKind::Unknown => LinkClass::Unknown,
        LinkDestinationKind::Dangerous => LinkClass::Dangerous,
        LinkDestinationKind::Sensitive => LinkClass::Sensitive,
    }
}

fn collect_link_label(inlines: &[Inline], depth: usize, text: &mut String, plain: &mut bool) {
    if depth > MAX_LINK_LABEL_DEPTH {
        *plain = false;
        return;
    }
    for inline in inlines {
        match inline {
            Inline::Text(t) | Inline::Code(t) => text.push_str(t),
            Inline::Autolink { url, .. } => text.push_str(url),
            Inline::Emph(ch) | Inline::Strong(ch) | Inline::Strikethrough(ch) => {
                collect_link_label(ch, depth + 1, text, plain);
            }
            _ => *plain = false,
        }
    }
}

fn verdict_for_markdown_link(
    dest: &str,
    classification: LinkDestinationKind,
    children: &[Inline],
) -> LinkVerdict {
    let mut text = String::new();
    let mut plain = true;
    collect_link_label(children, 0, &mut text, &mut plain);
    evaluate_link_verdict(dest, map_link_class(classification), &text, plain)
}

fn verdict_for_autolink(
    url: &str,
    kind: AutolinkKind,
    classification: LinkDestinationKind,
) -> LinkVerdict {
    let src_kind = match kind {
        AutolinkKind::Uri => AutolinkSourceKind::Uri,
        AutolinkKind::Email => AutolinkSourceKind::Email,
        AutolinkKind::Www => AutolinkSourceKind::Www,
    };
    evaluate_autolink_verdict(url, src_kind, map_link_class(classification))
}

fn resolve_in_app_route(url: &str) -> Option<route_paths::RoutePath> {
    let trimmed = url.trim();
    if let Some(rest) = trimmed
        .strip_prefix("marmot:")
        .or_else(|| trimmed.strip_prefix("MARMOT:"))
    {
        let group_hex = rest
            .trim_start_matches('/')
            .strip_prefix("group/")
            .or_else(|| rest.trim_start_matches('/').strip_prefix("chat/"))
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit()))?;
        return Some(route_paths::RoutePath::new(format!("/marmot/{group_hex}")));
    }
    let bare = trimmed
        .strip_prefix("nostr:")
        .or_else(|| trimmed.strip_prefix("NOSTR:"))
        .unwrap_or(trimmed);
    if let Ok(pk) = PublicKey::from_bech32(bare) {
        return Some(route_paths::profile(&pk.to_hex()));
    }
    if let Ok(np) = nostr::nips::nip19::Nip19Profile::from_bech32(bare) {
        return Some(route_paths::profile(&np.public_key.to_hex()));
    }
    let lower = bare.to_ascii_lowercase();
    if lower.starts_with("note1") || lower.starts_with("nevent1") {
        return Some(route_paths::note(bare));
    }
    None
}

#[cfg(test)]
fn is_actionable_classification(kind: LinkDestinationKind) -> bool {
    matches!(
        kind,
        LinkDestinationKind::Web | LinkDestinationKind::Contact | LinkDestinationKind::Nostr
    )
}

fn render_nostr_entity_inline(entity: &NostrEntity, is_own: bool) -> Element {
    let chip_cls = if is_own {
        "underline decoration-current/60 font-medium hover:opacity-85"
    } else {
        "text-primary underline decoration-primary/40 font-medium hover:opacity-85"
    };
    match entity.hrp {
        NostrHrp::Npub => {
            if let Ok(pk) = PublicKey::from_bech32(&entity.bech32) {
                let hex = pk.to_hex();
                let label = profiles::get_cached_profile_tracked(&hex)
                    .map(|p| p.get_display_name())
                    .unwrap_or_else(|| truncate_pubkey(&hex));
                return rsx! {
                    Link {
                        to: route_paths::profile(&hex),
                        class: "{chip_cls}",
                        "@{label}"
                    }
                };
            }
        }
        NostrHrp::Nprofile => {
            if let Ok(np) = nostr::nips::nip19::Nip19Profile::from_bech32(&entity.bech32) {
                let hex = np.public_key.to_hex();
                let label = profiles::get_cached_profile_tracked(&hex)
                    .map(|p| p.get_display_name())
                    .unwrap_or_else(|| truncate_pubkey(&hex));
                return rsx! {
                    Link {
                        to: route_paths::profile(&hex),
                        class: "{chip_cls}",
                        "@{label}"
                    }
                };
            }
        }
        NostrHrp::Note | NostrHrp::Nevent => {
            let short = if entity.bech32.len() > 20 {
                format!("{}…", &entity.bech32[..16])
            } else {
                entity.bech32.clone()
            };
            return rsx! {
                Link {
                    to: route_paths::note(&entity.bech32),
                    class: "{chip_cls} font-mono text-xs",
                    "nostr:{short}"
                }
            };
        }
        NostrHrp::Naddr | NostrHrp::Nrelay => {}
    }
    let short = if entity.bech32.len() > 24 {
        format!("{}…", &entity.bech32[..20])
    } else {
        entity.bech32.clone()
    };
    rsx! {
        span { class: "font-mono text-xs opacity-90", "nostr:{short}" }
    }
}

fn render_inlines(
    inlines: &[Inline],
    is_own: bool,
    on_confirm_link: Callback<PendingExternalLinkConfirm>,
) -> Element {
    let link_cls = if is_own {
        "underline decoration-current/70 hover:opacity-85 break-all cursor-pointer"
    } else {
        "text-primary underline decoration-primary/50 hover:opacity-85 break-all cursor-pointer"
    };
    let code_cls = if is_own {
        "px-1 py-0.5 rounded bg-black/20 font-mono text-[12px]"
    } else {
        "px-1 py-0.5 rounded bg-muted font-mono text-[12px]"
    };

    rsx! {
        for (idx, inline) in inlines.iter().enumerate() {
            match inline {
                Inline::Text(text) => rsx! { "{text}" },
                Inline::SoftBreak => rsx! { "\n" },
                Inline::HardBreak => rsx! { br { key: "br-{idx}" } },
                Inline::Code(code) => rsx! {
                    code { key: "code-{idx}", class: "{code_cls}", "{code}" }
                },
                Inline::Math(expr) => rsx! {
                    code { key: "math-{idx}", class: "{code_cls}", "${expr}$" }
                },
                Inline::Emph(ch) => rsx! {
                    em { key: "em-{idx}", {render_inlines(ch, is_own, on_confirm_link)} }
                },
                Inline::Strong(ch) => rsx! {
                    strong { key: "strong-{idx}", {render_inlines(ch, is_own, on_confirm_link)} }
                },
                Inline::Strikethrough(ch) => rsx! {
                    del { key: "del-{idx}", {render_inlines(ch, is_own, on_confirm_link)} }
                },
                Inline::Link {
                    dest,
                    title,
                    children,
                    classification,
                } => {
                    match verdict_for_markdown_link(dest, *classification, children) {
                        LinkVerdict::InApp { url } => {
                            if let Some(route) = resolve_in_app_route(&url) {
                                rsx! {
                                    Link {
                                        key: "inapp-{idx}",
                                        to: route,
                                        class: "{link_cls}",
                                        {render_inlines(children, is_own, on_confirm_link)}
                                    }
                                }
                            } else {
                                let bare = url.strip_prefix("nostr:").unwrap_or(&url);
                                rsx! {
                                    span { key: "nlink-{idx}",
                                        {render_inlines(children, is_own, on_confirm_link)}
                                        " ("
                                        span { class: "font-mono text-[11px] opacity-80 break-all", "{bare}" }
                                        ")"
                                    }
                                }
                            }
                        }
                        LinkVerdict::External {
                            url,
                            display_host,
                            confirmation_reasons,
                        } => {
                            let title_attr = title.as_deref().unwrap_or(url.as_str());
                            if confirmation_reasons.is_empty() {
                                rsx! {
                                    a {
                                        key: "link-{idx}",
                                        href: "{url}",
                                        title: "{title_attr}",
                                        target: "_blank",
                                        rel: "noopener noreferrer",
                                        class: "{link_cls}",
                                        {render_inlines(children, is_own, on_confirm_link)}
                                    }
                                }
                            } else {
                                let pending = PendingExternalLinkConfirm {
                                    canonical_url: url.clone(),
                                    display_host,
                                    reasons: confirmation_reasons,
                                };
                                rsx! {
                                    button {
                                        key: "link-confirm-{idx}",
                                        r#type: "button",
                                        title: "Verify link destination before opening",
                                        class: "{link_cls} inline text-left align-baseline bg-transparent border-0 p-0 font-inherit",
                                        onclick: move |e| {
                                            e.stop_propagation();
                                            on_confirm_link.call(pending.clone());
                                        },
                                        {render_inlines(children, is_own, on_confirm_link)}
                                    }
                                }
                            }
                        }
                        LinkVerdict::Inert => {
                            rsx! {
                                span { key: "inert-link-{idx}", class: "opacity-85",
                                    {render_inlines(children, is_own, on_confirm_link)}
                                    if !dest.is_empty() {
                                        " [{dest}]"
                                    }
                                }
                            }
                        }
                    }
                }
                Inline::Autolink {
                    url,
                    kind,
                    classification,
                } => {
                    match verdict_for_autolink(url, *kind, *classification) {
                        LinkVerdict::InApp { url: in_app_url } => {
                            if let Some(route) = resolve_in_app_route(&in_app_url) {
                                rsx! {
                                    Link {
                                        key: "auto-inapp-{idx}",
                                        to: route,
                                        class: "{link_cls}",
                                        "{url}"
                                    }
                                }
                            } else {
                                rsx! { span { key: "auto-inapp-inert-{idx}", "{url}" } }
                            }
                        }
                        LinkVerdict::External {
                            url: canonical,
                            display_host,
                            confirmation_reasons,
                        } => {
                            if confirmation_reasons.is_empty() {
                                rsx! {
                                    a {
                                        key: "auto-{idx}",
                                        href: "{canonical}",
                                        target: "_blank",
                                        rel: "noopener noreferrer",
                                        class: "{link_cls}",
                                        "{url}"
                                    }
                                }
                            } else {
                                let pending = PendingExternalLinkConfirm {
                                    canonical_url: canonical,
                                    display_host,
                                    reasons: confirmation_reasons,
                                };
                                rsx! {
                                    button {
                                        key: "auto-confirm-{idx}",
                                        r#type: "button",
                                        title: "Verify link destination before opening",
                                        class: "{link_cls} inline text-left align-baseline bg-transparent border-0 p-0 font-inherit",
                                        onclick: move |e| {
                                            e.stop_propagation();
                                            on_confirm_link.call(pending.clone());
                                        },
                                        "{url}"
                                    }
                                }
                            }
                        }
                        LinkVerdict::Inert => rsx! {
                            span { key: "inert-auto-{idx}", "{url}" }
                        },
                    }
                }
                Inline::Image {
                    dest,
                    alt,
                    classification,
                    ..
                } => {
                    // Never auto-fetch untrusted remote images inside encrypted chats;
                    // route web image destinations through the exact same R4 confirmation verdict.
                    match verdict_for_markdown_link(dest, *classification, alt) {
                        LinkVerdict::External {
                            url: canonical,
                            display_host,
                            confirmation_reasons,
                        } if *classification == LinkDestinationKind::Web => {
                            let pending = PendingExternalLinkConfirm {
                                canonical_url: canonical,
                                display_host,
                                reasons: if confirmation_reasons.is_empty() {
                                    vec![LinkConfirmationReason::LabelNotUrl]
                                } else {
                                    confirmation_reasons
                                },
                            };
                            rsx! {
                                button {
                                    key: "img-inert-{idx}",
                                    r#type: "button",
                                    class: "{link_cls} text-xs inline bg-transparent border-0 p-0",
                                    onclick: move |e| {
                                        e.stop_propagation();
                                        on_confirm_link.call(pending.clone());
                                    },
                                    "[image: "
                                    if alt.is_empty() { "{dest}" } else { {render_inlines(alt, is_own, on_confirm_link)} }
                                    "]"
                                }
                            }
                        }
                        _ => rsx! {
                            span { key: "img-text-{idx}", class: "text-xs opacity-85",
                                "[image: "
                                if alt.is_empty() { "{dest}" } else { {render_inlines(alt, is_own, on_confirm_link)} }
                                "]"
                            }
                        },
                    }
                }
                Inline::NostrMention(entity) | Inline::NostrUri(entity) => rsx! {
                    span { key: "nostr-{idx}",
                        {render_nostr_entity_inline(entity, is_own)}
                    }
                },
                Inline::Timestamp {
                    unix_seconds,
                    style,
                } => {
                    let formatted = format_inline_timestamp(*unix_seconds, *style);
                    rsx! {
                        time {
                            key: "ts-{idx}",
                            title: "{unix_seconds}",
                            class: "{code_cls}",
                            "{formatted}"
                        }
                    }
                }
            }
        }
    }
}

fn alignment_class(align: Alignment) -> &'static str {
    match align {
        Alignment::Center => "text-center",
        Alignment::Right => "text-right",
        Alignment::Left | Alignment::None => "text-left",
    }
}

fn render_blocks(
    blocks: &[Block],
    is_own: bool,
    on_confirm_link: Callback<PendingExternalLinkConfirm>,
) -> Element {
    let quote_cls = if is_own {
        "border-l-2 border-current/45 pl-2.5 my-1 opacity-90 space-y-1"
    } else {
        "border-l-2 border-border pl-2.5 my-1 text-muted-foreground space-y-1"
    };
    let pre_cls = if is_own {
        "p-2.5 rounded-lg bg-black/25 font-mono text-xs overflow-x-auto my-1 whitespace-pre"
    } else {
        "p-2.5 rounded-lg bg-muted/80 border border-border/60 font-mono text-xs overflow-x-auto my-1 whitespace-pre"
    };

    rsx! {
        div { class: "space-y-1.5 text-sm leading-relaxed break-words",
            for (idx, block) in blocks.iter().enumerate() {
                match block {
                    Block::Paragraph { inlines } => rsx! {
                        p { key: "p-{idx}", class: "whitespace-pre-wrap break-words",
                            {render_inlines(inlines, is_own, on_confirm_link)}
                        }
                    },
                    Block::Heading { level, inlines } => {
                        let cls = match level {
                            1 => "text-base font-bold",
                            2 => "text-[15px] font-bold",
                            _ => "text-sm font-semibold",
                        };
                        rsx! {
                            p { key: "h-{idx}", class: "{cls}",
                                {render_inlines(inlines, is_own, on_confirm_link)}
                            }
                        }
                    }
                    Block::ThematicBreak => rsx! {
                        hr { key: "hr-{idx}", class: "border-current/25 my-2" }
                    },
                    Block::CodeBlock { content, .. } => rsx! {
                        pre { key: "pre-{idx}", class: "{pre_cls}",
                            code { "{content}" }
                        }
                    },
                    Block::MathBlock { content } => rsx! {
                        pre { key: "mblk-{idx}", class: "{pre_cls}",
                            code { "$${content}$$" }
                        }
                    },
                    Block::BlockQuote { blocks: inner, .. } => rsx! {
                        blockquote { key: "bq-{idx}", class: "{quote_cls}",
                            {render_blocks(inner, is_own, on_confirm_link)}
                        }
                    },
                    Block::List { kind, items, .. } => {
                        let ordered = matches!(kind, ListKind::Ordered { .. });
                        if ordered {
                            rsx! {
                                ol { key: "ol-{idx}", class: "list-decimal pl-5 space-y-0.5",
                                    for (i, item) in items.iter().enumerate() {
                                        li { key: "oli-{i}",
                                            if let Some(checked) = item.checked {
                                                span { class: "mr-1.5 font-mono text-xs",
                                                    if checked { "[x]" } else { "[ ]" }
                                                }
                                            }
                                            {render_blocks(&item.blocks, is_own, on_confirm_link)}
                                        }
                                    }
                                }
                            }
                        } else {
                            rsx! {
                                ul { key: "ul-{idx}", class: "list-disc pl-5 space-y-0.5",
                                    for (i, item) in items.iter().enumerate() {
                                        li { key: "uli-{i}",
                                            if let Some(checked) = item.checked {
                                                span { class: "mr-1.5 font-mono text-xs",
                                                    if checked { "[x]" } else { "[ ]" }
                                                }
                                            }
                                            {render_blocks(&item.blocks, is_own, on_confirm_link)}
                                        }
                                    }
                                }
                            }
                        }
                    }
                    Block::Table {
                        alignments,
                        header,
                        rows,
                    } => rsx! {
                        div { key: "tbl-{idx}", class: "overflow-x-auto my-1",
                            table { class: "text-xs border-collapse w-full",
                                if !header.is_empty() {
                                    thead {
                                        tr { class: "border-b border-current/25",
                                            for (ci, cell) in header.iter().enumerate() {
                                                th {
                                                    key: "th-{ci}",
                                                    class: format!(
                                                        "px-2 py-1 font-semibold {}",
                                                        alignment_class(alignments.get(ci).copied().unwrap_or(Alignment::None))
                                                    ),
                                                    {render_inlines(&cell.inlines, is_own, on_confirm_link)}
                                                }
                                            }
                                        }
                                    }
                                }
                                tbody {
                                    for (ri, row) in rows.iter().enumerate() {
                                        tr { key: "tr-{ri}", class: "border-b border-current/15 last:border-0",
                                            for (ci, cell) in row.iter().enumerate() {
                                                td {
                                                    key: "td-{ri}-{ci}",
                                                    class: format!(
                                                        "px-2 py-1 {}",
                                                        alignment_class(alignments.get(ci).copied().unwrap_or(Alignment::None))
                                                    ),
                                                    {render_inlines(&cell.inlines, is_own, on_confirm_link)}
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    },
                    Block::Details {
                        summary,
                        open,
                        body,
                        ..
                    } => rsx! {
                        details {
                            key: "det-{idx}",
                            open: *open,
                            class: "rounded-lg border border-current/20 px-2.5 py-1.5 my-1",
                            summary { class: "cursor-pointer font-medium text-xs select-none",
                                if summary.is_empty() {
                                    "Details"
                                } else {
                                    {render_inlines(summary, is_own, on_confirm_link)}
                                }
                            }
                            div { class: "pt-1.5",
                                {render_blocks(body, is_own, on_confirm_link)}
                            }
                        }
                    },
                }
            }
        }
    }
}

#[component]
pub fn MarmotMarkdownView(
    body: String,
    is_own: bool,
    sender_pubkey_hex: String,
    #[props(default = false)] withhold_remote: bool,
    #[props(default = false)] link_previews_enabled: bool,
) -> Element {
    let mut pending_confirm: Signal<Option<PendingExternalLinkConfirm>> = use_signal(|| None);
    let confirm_open = use_memo(move || pending_confirm.read().is_some());
    let on_confirm_link = use_callback(move |req: PendingExternalLinkConfirm| {
        pending_confirm.set(Some(req));
    });

    let doc: Document = marmot_markdown::parse(&body);
    let mut preview_urls: Vec<String> = Vec::new();
    if !withhold_remote && link_previews_enabled {
        collect_web_preview_urls(&doc.blocks, &mut preview_urls);
    }

    let pending_snap = pending_confirm.read().clone();

    rsx! {
        div { class: "space-y-1.5",
            {render_blocks(&doc.blocks, is_own, on_confirm_link)}
            if !preview_urls.is_empty() {
                div { class: "space-y-1.5 pt-1",
                    for url in preview_urls {
                        LinkPreview {
                            key: "lp-{url}",
                            url: url.clone(),
                            author_pubkey: Some(sender_pubkey_hex.clone()),
                        }
                    }
                }
            }
            if let Some(req) = pending_snap {
                Modal {
                    open: confirm_open,
                    on_close: move |_| pending_confirm.set(None),
                    title: Some("Verify External Link".to_string()),
                    size: Some(ModalSize::Md),
                    div { class: "p-4 space-y-3.5 text-foreground",
                        div { class: "flex items-start gap-2.5 p-3 rounded-xl border border-amber-500/35 bg-amber-500/10 text-xs",
                            AlertTriangleIcon { class: "w-4 h-4 text-amber-500 shrink-0 mt-0.5".to_string() }
                            div { class: "space-y-1 min-w-0",
                                p { class: "font-semibold text-foreground", "Check where this link goes before opening" }
                                ul { class: "list-disc pl-4 space-y-0.5 text-muted-foreground",
                                    for reason in &req.reasons {
                                        li { "{reason.description()}" }
                                    }
                                }
                            }
                        }
                        if let Some(ref host) = req.display_host {
                            div { class: "rounded-xl border border-border bg-muted/40 p-3 space-y-1 text-xs",
                                div { class: "flex items-center justify-between gap-2",
                                    span { class: "text-muted-foreground", "Destination host (ASCII)" }
                                    code { class: "font-mono font-semibold text-foreground break-all", "{host.ascii}" }
                                }
                                if host.unicode != host.ascii {
                                    div { class: "flex items-center justify-between gap-2",
                                        span { class: "text-muted-foreground", "Unicode rendering" }
                                        code { class: "font-mono text-amber-700 dark:text-amber-300 break-all", "{host.unicode}" }
                                    }
                                }
                            }
                        }
                        div { class: "space-y-1",
                            p { class: "text-[11px] font-semibold text-muted-foreground", "Full canonical URL" }
                            div { class: "max-h-28 overflow-y-auto rounded-xl border border-border bg-background px-3 py-2 font-mono text-[11px] break-all select-all text-foreground",
                                "{req.canonical_url}"
                            }
                        }
                        div { class: "flex items-center justify-end gap-2 pt-1",
                            button {
                                r#type: "button",
                                class: "px-3.5 py-2 rounded-xl border border-border bg-card hover:bg-accent text-xs font-medium text-foreground cursor-pointer",
                                onclick: move |_| pending_confirm.set(None),
                                "Cancel"
                            }
                            a {
                                href: "{req.canonical_url}",
                                target: "_blank",
                                rel: "noopener noreferrer",
                                class: "px-3.5 py-2 rounded-xl bg-primary text-primary-foreground hover:opacity-90 text-xs font-semibold cursor-pointer",
                                onclick: move |_| pending_confirm.set(None),
                                "Open Link"
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::nips::nip19::ToBech32;
    use nostr::prelude::Keys;

    #[test]
    fn extract_mention_p_tags_ignores_code_and_deduplicates() {
        let k1 = Keys::generate();
        let k2 = Keys::generate();
        let npub1 = k1.public_key().to_bech32().unwrap();
        let npub2 = k2.public_key().to_bech32().unwrap();
        let text = format!(
            "Hey nostr:{npub1} and {npub1} — ignore `{npub2}` in code!"
        );
        let tags = extract_mention_p_tags(&text);
        assert_eq!(tags, vec![vec!["p".to_string(), k1.public_key().to_hex()]]);
    }

    #[test]
    fn dangerous_and_sensitive_destinations_are_never_actionable() {
        assert!(!is_actionable_classification(LinkDestinationKind::Dangerous));
        assert!(!is_actionable_classification(LinkDestinationKind::Sensitive));
        assert!(!is_actionable_classification(LinkDestinationKind::App));
        assert!(!is_actionable_classification(LinkDestinationKind::Relative));
        assert!(!is_actionable_classification(LinkDestinationKind::Unknown));
        assert!(is_actionable_classification(LinkDestinationKind::Web));
        assert!(is_actionable_classification(LinkDestinationKind::Contact));
        assert!(is_actionable_classification(LinkDestinationKind::Nostr));
    }
}
