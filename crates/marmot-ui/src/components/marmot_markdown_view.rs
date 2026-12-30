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
use nostrblue_platform::timestamp::now_secs;
use nostrblue_platform::timezone::{local_iana_timezone, zoned_parts_from_utc};
use nostrblue_protocol::format::truncate_pubkey;
use nostrblue_shared_ui::components::LinkPreview;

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

fn render_inlines(inlines: &[Inline], is_own: bool) -> Element {
    let link_cls = if is_own {
        "underline decoration-current/70 hover:opacity-85 break-all"
    } else {
        "text-primary underline decoration-primary/50 hover:opacity-85 break-all"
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
                    em { key: "em-{idx}", {render_inlines(ch, is_own)} }
                },
                Inline::Strong(ch) => rsx! {
                    strong { key: "strong-{idx}", {render_inlines(ch, is_own)} }
                },
                Inline::Strikethrough(ch) => rsx! {
                    del { key: "del-{idx}", {render_inlines(ch, is_own)} }
                },
                Inline::Link {
                    dest,
                    title,
                    children,
                    classification,
                } => {
                    if is_actionable_classification(*classification) {
                        let title_attr = title.as_deref().unwrap_or(dest.as_str());
                        if *classification == LinkDestinationKind::Nostr {
                            let bare = dest.strip_prefix("nostr:").unwrap_or(dest);
                            rsx! {
                                span { key: "nlink-{idx}", title: "{title_attr}",
                                    {render_inlines(children, is_own)}
                                    " ("
                                    span { class: "font-mono text-[11px] opacity-80 break-all", "{bare}" }
                                    ")"
                                }
                            }
                        } else {
                            rsx! {
                                a {
                                    key: "link-{idx}",
                                    href: "{dest}",
                                    title: "{title_attr}",
                                    target: "_blank",
                                    rel: "noopener noreferrer",
                                    class: "{link_cls}",
                                    {render_inlines(children, is_own)}
                                }
                            }
                        }
                    } else {
                        // Dangerous / Sensitive (nsec!) / App / Relative / Unknown stay strictly inert.
                        rsx! {
                            span { key: "inert-link-{idx}", class: "opacity-85",
                                {render_inlines(children, is_own)}
                                if !dest.is_empty() {
                                    " [{dest}]"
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
                    if is_actionable_classification(*classification) {
                        let href = match kind {
                            AutolinkKind::Www => format!("https://{url}"),
                            AutolinkKind::Email => {
                                if url.starts_with("mailto:") {
                                    url.clone()
                                } else {
                                    format!("mailto:{url}")
                                }
                            }
                            AutolinkKind::Uri => url.clone(),
                        };
                        rsx! {
                            a {
                                key: "auto-{idx}",
                                href: "{href}",
                                target: "_blank",
                                rel: "noopener noreferrer",
                                class: "{link_cls}",
                                "{url}"
                            }
                        }
                    } else {
                        rsx! {
                            span { key: "inert-auto-{idx}", "{url}" }
                        }
                    }
                }
                Inline::Image {
                    dest,
                    alt,
                    classification,
                    ..
                } => {
                    // Never auto-fetch untrusted remote images inside encrypted chats.
                    if *classification == LinkDestinationKind::Web {
                        rsx! {
                            a {
                                key: "img-inert-{idx}",
                                href: "{dest}",
                                target: "_blank",
                                rel: "noopener noreferrer",
                                class: "{link_cls} text-xs",
                                "[image: "
                                if alt.is_empty() { "{dest}" } else { {render_inlines(alt, is_own)} }
                                "]"
                            }
                        }
                    } else {
                        rsx! {
                            span { key: "img-text-{idx}", class: "text-xs opacity-85",
                                "[image: "
                                if alt.is_empty() { "{dest}" } else { {render_inlines(alt, is_own)} }
                                "]"
                            }
                        }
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

fn render_blocks(blocks: &[Block], is_own: bool) -> Element {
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
                            {render_inlines(inlines, is_own)}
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
                                {render_inlines(inlines, is_own)}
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
                            {render_blocks(inner, is_own)}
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
                                            {render_blocks(&item.blocks, is_own)}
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
                                            {render_blocks(&item.blocks, is_own)}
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
                                                    {render_inlines(&cell.inlines, is_own)}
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
                                                    {render_inlines(&cell.inlines, is_own)}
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
                                    {render_inlines(summary, is_own)}
                                }
                            }
                            div { class: "pt-1.5",
                                {render_blocks(body, is_own)}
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
    let doc: Document = marmot_markdown::parse(&body);
    let mut preview_urls: Vec<String> = Vec::new();
    if !withhold_remote && link_previews_enabled {
        collect_web_preview_urls(&doc.blocks, &mut preview_urls);
    }

    rsx! {
        div { class: "space-y-1.5",
            {render_blocks(&doc.blocks, is_own)}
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
