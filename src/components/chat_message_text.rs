//! Safe rich-text rendering and reaction aggregation helpers for encrypted
//! direct messages (NIP-17) and Marmot MLS group bubbles.
//!
//! Intentionally avoids auto-fetching external URLs/embeds so private chat
//! links never leak IP or metadata to third-party origins before the user
//! explicitly clicks them.

use crate::routes::Route;
use crate::stores::profiles;
use crate::utils::truncate_pubkey;
use dioxus::prelude::*;
use nostr::nips::nip19::{FromBech32, Nip19};
use nostrblue_protocol::parsing::nostr_entities::clean_url_trailing_punctuation;
use nostrblue_protocol::validation::safe_external_href;
use std::sync::LazyLock;
use regex::Regex;

/// Quick-reaction emojis shared across NIP-17 DMs and Marmot MLS groups.
pub const QUICK_REACTIONS: &[&str] = &["❤️", "👍", "😂", "🔥", "⚡", "🙏"];

static CHAT_TOKEN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)
        (?P<url>https?://[^\s<>]+)
        | (?P<nostr>(?:nostr:)?(?:npub1|nprofile1|note1|nevent1|naddr1)[02-9ac-hj-np-z]{16,})
        | (?P<hashtag>(?:^|[\s(])\#[A-Za-z0-9_]{1,64})
        ",
    )
    .expect("valid chat tokenizer regex")
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChatSegment {
    Plain(String),
    Url { href: String, display: String },
    ProfileMention { bech32: String, pubkey_hex: String },
    EntityLink { bech32: String, label: String },
    Hashtag(String),
}

fn push_plain(out: &mut Vec<ChatSegment>, text: &str) {
    if text.is_empty() {
        return;
    }
    if let Some(ChatSegment::Plain(prev)) = out.last_mut() {
        prev.push_str(text);
    } else {
        out.push(ChatSegment::Plain(text.to_string()));
    }
}

/// Tokenize chat text into safe clickable segments without dropping any text
/// or mutating trailing punctuation.
pub fn tokenize_chat_text(input: &str) -> Vec<ChatSegment> {
    let mut out = Vec::new();
    let mut cursor = 0usize;

    for caps in CHAT_TOKEN_RE.captures_iter(input) {
        let Some(whole) = caps.get(0) else {
            continue;
        };
        if whole.start() > cursor {
            push_plain(&mut out, &input[cursor..whole.start()]);
        }

        if let Some(m) = caps.name("url") {
            let raw = m.as_str();
            let cleaned = clean_url_trailing_punctuation(raw);
            let trailing = &raw[cleaned.len()..];
            if let Some(href) = safe_external_href(cleaned) {
                out.push(ChatSegment::Url {
                    href,
                    display: cleaned.to_string(),
                });
            } else {
                push_plain(&mut out, cleaned);
            }
            push_plain(&mut out, trailing);
        } else if let Some(m) = caps.name("nostr") {
            let raw = m.as_str();
            let bech32 = raw.strip_prefix("nostr:").unwrap_or(raw);
            match Nip19::from_bech32(bech32) {
                Ok(Nip19::Pubkey(pk)) => {
                    out.push(ChatSegment::ProfileMention {
                        bech32: bech32.to_string(),
                        pubkey_hex: pk.to_hex(),
                    });
                }
                Ok(Nip19::Profile(p)) => {
                    out.push(ChatSegment::ProfileMention {
                        bech32: bech32.to_string(),
                        pubkey_hex: p.public_key.to_hex(),
                    });
                }
                Ok(_) => {
                    let prefix_end = bech32.len().min(14);
                    out.push(ChatSegment::EntityLink {
                        bech32: bech32.to_string(),
                        label: format!("{}…", &bech32[..prefix_end]),
                    });
                }
                Err(_) => {
                    push_plain(&mut out, raw);
                }
            }
        } else if let Some(m) = caps.name("hashtag") {
            let raw = m.as_str();
            if let Some(hash_idx) = raw.find('#') {
                push_plain(&mut out, &raw[..hash_idx]);
                let tag = &raw[hash_idx + 1..];
                out.push(ChatSegment::Hashtag(tag.to_string()));
            } else {
                push_plain(&mut out, raw);
            }
        }

        cursor = whole.end();
    }

    if cursor < input.len() {
        push_plain(&mut out, &input[cursor..]);
    }
    out
}

/// Deduplicate `(sender_hex, emoji)` reactions and return `(emoji, count, reacted_by_me)`
/// sorted deterministically by count descending then emoji.
#[cfg(test)]
pub fn aggregate_reaction_counts(
    entries: &[(String, String)],
    our_pubkey_hex: &str,
) -> Vec<(String, usize, bool)> {
    use nostrblue_protocol::CompactSortExt;
    use std::collections::{BTreeMap, HashSet};
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut counts: BTreeMap<String, (usize, bool)> = BTreeMap::new();
    for (sender, emoji) in entries {
        let clean_emoji = if emoji.trim().is_empty() || emoji.trim() == "+" {
            "❤️".to_string()
        } else {
            emoji.trim().to_string()
        };
        let sender_lc = sender.to_ascii_lowercase();
        if !seen.insert((sender_lc.clone(), clean_emoji.clone())) {
            continue;
        }
        let slot = counts.entry(clean_emoji).or_insert((0, false));
        slot.0 += 1;
        if !our_pubkey_hex.is_empty() && sender_lc.eq_ignore_ascii_case(our_pubkey_hex) {
            slot.1 = true;
        }
    }
    let mut out: Vec<(String, usize, bool)> = counts
        .into_iter()
        .map(|(emoji, (count, mine))| (emoji, count, mine))
        .collect();
    out.sort_compact_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    out
}

/// Render encrypted chat message text with safe clickable URLs, Nostr profile
/// mentions, entity links, and hashtags (zero raw HTML, zero auto-fetches).
#[component]
pub fn ChatMessageText(
    content: String,
    #[props(default = false)] on_primary_bg: bool,
) -> Element {
    let segments = tokenize_chat_text(&content);
    let link_class = if on_primary_bg {
        "underline decoration-current/70 hover:opacity-85 break-all"
    } else {
        "text-blue-600 dark:text-blue-400 underline hover:opacity-85 break-all"
    };
    let mention_class = if on_primary_bg {
        "underline decoration-dotted font-medium hover:opacity-85"
    } else {
        "text-primary font-medium hover:underline"
    };

    rsx! {
        p {
            class: "text-sm whitespace-pre-wrap break-words",
            style: "word-break: break-word; overflow-wrap: anywhere; hyphens: auto;",
            for (idx, seg) in segments.into_iter().enumerate() {
                match seg {
                    ChatSegment::Plain(text) => rsx! {
                        span { key: "seg-{idx}", "{text}" }
                    },
                    ChatSegment::Url { href, display } => rsx! {
                        a {
                            key: "seg-{idx}",
                            href: "{href}",
                            target: "_blank",
                            rel: "noopener noreferrer",
                            class: "{link_class}",
                            "{display}"
                        }
                    },
                    ChatSegment::ProfileMention { bech32, pubkey_hex } => {
                        let label = profiles::get_cached_profile_tracked(&pubkey_hex)
                            .map(|p| p.get_display_name())
                            .unwrap_or_else(|| truncate_pubkey(&pubkey_hex));
                        rsx! {
                            Link {
                                key: "seg-{idx}",
                                to: Route::AddressViewer { address: bech32 },
                                class: "{mention_class}",
                                "@{label}"
                            }
                        }
                    }
                    ChatSegment::EntityLink { bech32, label } => rsx! {
                        Link {
                            key: "seg-{idx}",
                            to: Route::Nip19Handler { identifier: bech32 },
                            class: "{mention_class}",
                            "{label}"
                        }
                    },
                    ChatSegment::Hashtag(tag) => rsx! {
                        Link {
                            key: "seg-{idx}",
                            to: Route::Hashtag { tag: tag.clone() },
                            class: "{mention_class}",
                            "#{tag}"
                        }
                    },
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenize_preserves_text_and_extracts_links_and_hashtags() {
        let segs = tokenize_chat_text("Check https://nostr.blue/docs, #nostr!");
        assert_eq!(segs.len(), 5);
        assert_eq!(segs[0], ChatSegment::Plain("Check ".to_string()));
        assert_eq!(
            segs[1],
            ChatSegment::Url {
                href: "https://nostr.blue/docs".to_string(),
                display: "https://nostr.blue/docs".to_string(),
            }
        );
        assert_eq!(segs[2], ChatSegment::Plain(", ".to_string()));
        assert_eq!(segs[3], ChatSegment::Hashtag("nostr".to_string()));
        assert_eq!(segs[4], ChatSegment::Plain("!".to_string()));
    }

    #[test]
    fn aggregate_reaction_counts_deduplicates_per_sender_and_normalizes_plus() {
        let entries = vec![
            ("aa".to_string(), "+".to_string()),
            ("aa".to_string(), "❤️".to_string()),
            ("bb".to_string(), "❤️".to_string()),
            ("bb".to_string(), "🔥".to_string()),
        ];
        let agg = aggregate_reaction_counts(&entries, "aa");
        assert_eq!(
            agg,
            vec![("❤️".to_string(), 2, true), ("🔥".to_string(), 1, false)]
        );
    }
}
