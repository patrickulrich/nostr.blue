//! Shared multi-protocol messaging types for unified `/dms`, standalone
//! `/marmot`, and Settings → Messages (`DmPrefsData`).
//!
//! Pure data types with zero Dioxus, platform, or store dependencies.

use serde::{Deserialize, Serialize};

/// Messaging protocol feeds that can appear in the unified `/dms` inbox
/// and drive background watchers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatFeedType {
    /// NIP-17 gift-wrapped private direct & group messages (`kind 1059`).
    Nip17,
    /// Legacy NIP-04 encrypted direct messages (`kind 4`).
    Nip04,
    /// Marmot / MLS encrypted group & 1:1 chats (`kind 445` / `442` / `444`).
    Marmot,
    /// NIP-29 relay-managed group chats (opt-in in `/dms`, always available at `/groups`).
    Nip29,
    /// NIP-28 public chat channels (opt-in in `/dms`, always available at `/chats`).
    Nip28,
}

impl ChatFeedType {
    /// All protocol feeds in canonical display order.
    pub const ALL: [Self; 5] = [
        Self::Nip17,
        Self::Nip04,
        Self::Marmot,
        Self::Nip29,
        Self::Nip28,
    ];

    /// Default enabled feeds for new or unconfigured accounts.
    ///
    /// Standard direct messaging protocols (`Nip17`, `Nip04`) are enabled by
    /// default so `/dms` works out of the box with zero unsolicited signing
    /// prompts. Marmot MLS (`Marmot`) and public/relay spaces (`Nip29`, `Nip28`)
    /// stay opt-in (enabled via `/welcome` or `/settings/messages`) so accounts
    /// using NIP-07/NIP-46/NIP-55 signers never receive unexpected MLS identity
    /// proof or KeyPackage signature prompts on login.
    pub fn default_enabled() -> Vec<Self> {
        vec![Self::Nip17, Self::Nip04]
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Nip17 => "NIP-17 Private DMs",
            Self::Nip04 => "NIP-04 Legacy DMs",
            Self::Marmot => "Marmot (MLS) Encrypted Chats",
            Self::Nip29 => "NIP-29 Relay Groups",
            Self::Nip28 => "NIP-28 Public Channels",
        }
    }

    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Nip17 => "NIP-17",
            Self::Nip04 => "NIP-04",
            Self::Marmot => "Marmot",
            Self::Nip29 => "Groups",
            Self::Nip28 => "Channels",
        }
    }

    pub const fn description(self) -> &'static str {
        match self {
            Self::Nip17 => "Gift-wrapped private 1:1 and small group direct messages (NIP-17 / NIP-59).",
            Self::Nip04 => "Legacy kind-4 direct messages for backwards compatibility with older clients.",
            Self::Marmot => "Forward-secret, post-quantum-capable MLS encrypted 1:1 and group chats.",
            Self::Nip29 => "Include joined NIP-29 relay-managed groups inside /dms alongside DMs.",
            Self::Nip28 => "Include joined NIP-28 public chat channels inside /dms alongside DMs.",
        }
    }

    pub const fn is_direct(self) -> bool {
        matches!(self, Self::Nip17 | Self::Nip04)
    }
}

/// Serde default helper returning `[Nip17, Nip04]`.
pub fn default_enabled_chat_feeds() -> Vec<ChatFeedType> {
    ChatFeedType::default_enabled()
}

/// Layout mode for opt-in NIP-29 relay groups inside the unified `/dms` list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Nip29InboxMode {
    /// Interleave each joined NIP-29 group inline by latest activity.
    #[default]
    Inline,
    /// Collapse joined NIP-29 groups under one row per relay host.
    GroupedByRelay,
}

/// Per-conversation notification & badge behavior.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatNotificationMode {
    /// Count every unread message (and pending invite) in badges and alerts.
    #[default]
    All,
    /// Count only messages that explicitly mention (`p`-tag) our pubkey.
    MentionsOnly,
    /// Suppress unread badges and OS alerts completely for this room.
    Muted,
}

impl ChatNotificationMode {
    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "All messages",
            Self::MentionsOnly => "Mentions only",
            Self::Muted => "Muted",
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::MentionsOnly => "mentions_only",
            Self::Muted => "muted",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "mentions_only" => Self::MentionsOnly,
            "muted" => Self::Muted,
            _ => Self::All,
        }
    }
}

/// Canonical identifier for any conversation across all supported protocols.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum UnifiedChatId {
    /// NIP-17 or NIP-04 direct/group DM keyed by canonical sorted hex pubkey(s).
    Direct(String),
    /// Marmot MLS group keyed by lowercase `mls_group_id_hex`.
    Marmot(String),
    /// Individual NIP-29 relay group.
    Nip29 { relay: String, group_id: String },
    /// Grouped NIP-29 relay folder when `Nip29InboxMode::GroupedByRelay` is active.
    Nip29Relay { relay: String },
    /// NIP-28 public channel keyed by channel creation event ID hex.
    Nip28(String),
}

impl UnifiedChatId {
    /// Canonical room key shared with `DM_LAST_READ`, `DM_DRAFTS`, and `DM_PREFS`.
    pub fn room_key(&self) -> String {
        match self {
            Self::Direct(k) => k.to_ascii_lowercase(),
            Self::Marmot(g) => format!("mls:{}", g.to_ascii_lowercase()),
            Self::Nip29 { relay, group_id } => format!(
                "nip29:{}:{}",
                normalize_relay_key(relay),
                group_id.trim()
            ),
            Self::Nip29Relay { relay } => format!("nip29-relay:{}", normalize_relay_key(relay)),
            Self::Nip28(ch) => format!("nip28:{}", ch.to_ascii_lowercase()),
        }
    }

    /// Stable DOM/fragment key suitable for 1-element keyed detail remounting.
    pub fn stable_key(&self) -> String {
        match self {
            Self::Direct(k) => format!("direct:{}", k.to_ascii_lowercase()),
            Self::Marmot(g) => format!("marmot:{}", g.to_ascii_lowercase()),
            Self::Nip29 { relay, group_id } => {
                format!("nip29:{}:{}", normalize_relay_key(relay), group_id.trim())
            }
            Self::Nip29Relay { relay } => format!("nip29-relay:{}", normalize_relay_key(relay)),
            Self::Nip28(ch) => format!("nip28:{}", ch.to_ascii_lowercase()),
        }
    }
}

fn normalize_relay_key(relay: &str) -> String {
    relay.trim().trim_end_matches('/').to_ascii_lowercase()
}

/// Top-level inbox bucket shared by `/dms` and `/marmot`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnifiedChatBucket {
    Known,
    Requests,
    Archived,
}

/// Visual avatar specification for a unified conversation row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum UnifiedChatAvatar {
    /// Single-peer conversation avatar resolved from profile cache.
    SingleUser(String),
    /// Multi-member avatar stack (up to 3 pubkeys).
    MultiUser(Vec<String>),
    /// Plain HTTPS image URL (e.g. NIP-29/NIP-28 group avatar or `0x8007` URL).
    ImageUrl(String),
    /// Encrypted Marmot `0x8002` group avatar decrypted on demand via `MarmotUiPort`.
    EncryptedMarmotAvatar {
        mls_group_id_hex: String,
        blob_hash_hex: String,
    },
    /// Relay host avatar / icon for a grouped NIP-29 relay row.
    RelayIcon(String),
}

/// Lightweight plain-text preview sanitizer stripping common Markdown syntax
/// so inbox rows never display raw `**bold**` or `[link](url)` markup.
pub fn sanitize_chat_preview(raw: &str, max_chars: usize) -> String {
    let single_line = raw
        .replace(['\r', '\n', '\t'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let mut cleaned = String::with_capacity(single_line.len());
    let chars: Vec<char> = single_line.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        // Strip markdown image/link brackets: `[label](url)` -> `label`
        if c == '!' && i + 1 < chars.len() && chars[i + 1] == '[' {
            i += 1;
            continue;
        }
        if c == '['
            && let Some(close_bracket) = chars[i + 1..].iter().position(|&ch| ch == ']')
        {
            let close_idx = i + 1 + close_bracket;
            if close_idx + 1 < chars.len() && chars[close_idx + 1] == '('
                && let Some(close_paren) = chars[close_idx + 2..].iter().position(|&ch| ch == ')')
            {
                for &label_ch in &chars[i + 1..close_idx] {
                    cleaned.push(label_ch);
                }
                i = close_idx + 2 + close_paren + 1;
                continue;
            }
        }
        if matches!(c, '*' | '_' | '`' | '~') {
            i += 1;
            continue;
        }
        cleaned.push(c);
        i += 1;
    }
    let trimmed = cleaned.trim();
    if trimmed.chars().count() > max_chars {
        let mut out: String = trimmed.chars().take(max_chars).collect();
        out.push('…');
        out
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_enabled_feeds_exclude_marmot_nip29_and_nip28() {
        let defaults = default_enabled_chat_feeds();
        assert_eq!(defaults, vec![ChatFeedType::Nip17, ChatFeedType::Nip04]);
        assert!(!defaults.contains(&ChatFeedType::Marmot));
        assert!(!defaults.contains(&ChatFeedType::Nip29));
        assert!(!defaults.contains(&ChatFeedType::Nip28));
    }

    #[test]
    fn room_key_canonicalizes_across_protocols() {
        assert_eq!(UnifiedChatId::Direct("ABCD".into()).room_key(), "abcd");
        assert_eq!(UnifiedChatId::Marmot("DEAD".into()).room_key(), "mls:dead");
        assert_eq!(
            UnifiedChatId::Nip29 {
                relay: "WSS://Groups.Example.COM/".into(),
                group_id: "rust".into(),
            }
            .room_key(),
            "nip29:wss://groups.example.com:rust"
        );
        assert_eq!(
            UnifiedChatId::Nip29Relay {
                relay: "wss://relay.example.com/".into(),
            }
            .room_key(),
            "nip29-relay:wss://relay.example.com"
        );
        assert_eq!(UnifiedChatId::Nip28("FF00".into()).room_key(), "nip28:ff00");
    }

    #[test]
    fn sanitize_chat_preview_strips_markdown_and_truncates() {
        let out = sanitize_chat_preview("**Hello** [world](https://example.com)\nnext `line`", 80);
        assert_eq!(out, "Hello world next line");
        let trunc = sanitize_chat_preview("abcdefghij", 5);
        assert_eq!(trunc, "abcde…");
    }
}
