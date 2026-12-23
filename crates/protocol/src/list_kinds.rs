//! Nostr List Event Kinds, Categories, and Specifications
//!
//! Covers NIP-51 Lists & Sets, interoperable Subscribable Mute Sets (`30029`/`10026`),
//! NIP-37 Private Outbox (`10013`), and NBIP-04 Stealth Encrypted Lists (`30078`).
//! Reference: https://github.com/nostr-protocol/nips/blob/master/51.md

// ── Replaceable singleton lists (10000–19999) ────────────────────────────
pub const KIND_MUTE_LIST: u16 = 10000;
pub const KIND_PINNED_NOTES: u16 = 10001;
pub const KIND_RELAY_LIST: u16 = 10002;
pub const KIND_BOOKMARKS: u16 = 10003;
pub const KIND_COMMUNITIES: u16 = 10004;
pub const KIND_PUBLIC_CHATS: u16 = 10005;
pub const KIND_BLOCKED_RELAYS: u16 = 10006;
pub const KIND_SEARCH_RELAYS: u16 = 10007;
pub const KIND_SIMPLE_GROUPS: u16 = 10009;
pub const KIND_FAVORITE_RELAYS: u16 = 10012;
pub const KIND_PRIVATE_OUTBOX: u16 = 10013;
pub const INTEREST_LIST: u16 = 10015;
pub const KIND_MEDIA_FOLLOWS: u16 = 10020;
pub const KIND_SUBSCRIBED_MUTE_SETS: u16 = 10026;
pub const KIND_USER_EMOJIS: u16 = 10030;
pub const KIND_DM_RELAYS: u16 = 10050;
pub const KIND_GOOD_WIKI_AUTHORS: u16 = 10101;
pub const KIND_GOOD_WIKI_RELAYS: u16 = 10102;

// ── Addressable named sets (30000–39999) ─────────────────────────────────
pub const NAMED_PEOPLE: u16 = 30000;
pub const KIND_GENERIC_LIST: u16 = 30001;
pub const NAMED_RELAYS: u16 = 30002;
pub const NAMED_BOOKMARKS: u16 = 30003;
pub const NAMED_CURATIONS: u16 = 30004;
pub const KIND_VIDEO_CURATION: u16 = 30005;
pub const KIND_PICTURE_CURATION: u16 = 30006;
pub const INTEREST_SET: u16 = 30015;
pub const KIND_MUTE_SET: u16 = 30029;
pub const KIND_EMOJI_SET: u16 = 30030;
pub const KIND_RELEASE_ARTIFACT_SET: u16 = 30063;
pub const KIND_STEALTH_PRIVATE_LIST: u16 = 30078;
pub const KIND_APP_CURATION: u16 = 30267;

/// Parameterized replaceable NIP-51 set kinds (30000-series) surfaced in pickers
pub const LIST_KINDS: &[u16] = &[
    NAMED_PEOPLE,
    NAMED_RELAYS,
    NAMED_BOOKMARKS,
    NAMED_CURATIONS,
    INTEREST_SET,
];

/// All NIP-51 list & set kinds surfaced in the user's lists/feed pickers
pub const ALL_LIST_KINDS: &[u16] = &[
    INTEREST_LIST,
    NAMED_PEOPLE,
    NAMED_RELAYS,
    NAMED_BOOKMARKS,
    NAMED_CURATIONS,
    KIND_VIDEO_CURATION,
    KIND_PICTURE_CURATION,
    INTEREST_SET,
    KIND_MUTE_SET,
    KIND_EMOJI_SET,
];

/// Every singleton + set kind managed by the `/lists` Control Center.
pub const CONTROL_CENTER_LIST_KINDS: &[u16] = &[
    KIND_MUTE_LIST,
    KIND_PINNED_NOTES,
    KIND_BOOKMARKS,
    KIND_COMMUNITIES,
    KIND_PUBLIC_CHATS,
    KIND_BLOCKED_RELAYS,
    KIND_SEARCH_RELAYS,
    KIND_SIMPLE_GROUPS,
    KIND_FAVORITE_RELAYS,
    KIND_PRIVATE_OUTBOX,
    INTEREST_LIST,
    KIND_MEDIA_FOLLOWS,
    KIND_SUBSCRIBED_MUTE_SETS,
    KIND_USER_EMOJIS,
    KIND_DM_RELAYS,
    KIND_GOOD_WIKI_AUTHORS,
    KIND_GOOD_WIKI_RELAYS,
    NAMED_PEOPLE,
    NAMED_RELAYS,
    NAMED_BOOKMARKS,
    NAMED_CURATIONS,
    KIND_VIDEO_CURATION,
    KIND_PICTURE_CURATION,
    INTEREST_SET,
    KIND_MUTE_SET,
    KIND_EMOJI_SET,
    KIND_RELEASE_ARTIFACT_SET,
    KIND_APP_CURATION,
];

/// Five top-level tabs of the `/lists` Control Center.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ListCategory {
    People,
    Interests,
    Saved,
    Safety,
    RelaysAndEmoji,
}

impl ListCategory {
    pub const ALL: &'static [Self] = &[
        Self::People,
        Self::Interests,
        Self::Saved,
        Self::Safety,
        Self::RelaysAndEmoji,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::People => "People",
            Self::Interests => "Interests",
            Self::Saved => "Saved",
            Self::Safety => "Safety",
            Self::RelaysAndEmoji => "Relays & Emoji",
        }
    }
}

/// Static protocol metadata for a Nostr list/set kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListKindSpec {
    pub kind: u16,
    pub name: &'static str,
    pub short_name: &'static str,
    pub description: &'static str,
    pub category: ListCategory,
    pub is_singleton: bool,
    pub supports_private_items: bool,
    pub supports_stealth: bool,
    pub primary_item_tag: &'static str,
}

pub const LIST_KIND_SPECS: &[ListKindSpec] = &[
    ListKindSpec {
        kind: NAMED_PEOPLE,
        name: "People List",
        short_name: "People",
        description: "Organize contacts into circles, feeds, and private groups",
        category: ListCategory::People,
        is_singleton: false,
        supports_private_items: true,
        supports_stealth: true,
        primary_item_tag: "p",
    },
    ListKindSpec {
        kind: KIND_GOOD_WIKI_AUTHORS,
        name: "Trusted Wiki Authors",
        short_name: "Wiki Authors",
        description: "Authors prioritized when viewing wiki articles",
        category: ListCategory::People,
        is_singleton: true,
        supports_private_items: true,
        supports_stealth: false,
        primary_item_tag: "p",
    },
    ListKindSpec {
        kind: KIND_MEDIA_FOLLOWS,
        name: "Media Follows",
        short_name: "Media",
        description: "Photographers and visual creators followed for media feeds",
        category: ListCategory::People,
        is_singleton: true,
        supports_private_items: true,
        supports_stealth: false,
        primary_item_tag: "p",
    },
    ListKindSpec {
        kind: INTEREST_LIST,
        name: "Interests",
        short_name: "Interests",
        description: "Topics and hashtags that personalize your discovery feeds",
        category: ListCategory::Interests,
        is_singleton: true,
        supports_private_items: true,
        supports_stealth: false,
        primary_item_tag: "t",
    },
    ListKindSpec {
        kind: INTEREST_SET,
        name: "Interest Set",
        short_name: "Interests",
        description: "Named hashtag bundles for topic feeds",
        category: ListCategory::Interests,
        is_singleton: false,
        supports_private_items: true,
        supports_stealth: true,
        primary_item_tag: "t",
    },
    ListKindSpec {
        kind: KIND_COMMUNITIES,
        name: "Communities",
        short_name: "Communities",
        description: "Joined NIP-72 moderated communities",
        category: ListCategory::Interests,
        is_singleton: true,
        supports_private_items: true,
        supports_stealth: false,
        primary_item_tag: "a",
    },
    ListKindSpec {
        kind: KIND_PUBLIC_CHATS,
        name: "Public Chats",
        short_name: "Chats",
        description: "Joined NIP-28 public chat channels",
        category: ListCategory::Interests,
        is_singleton: true,
        supports_private_items: true,
        supports_stealth: false,
        primary_item_tag: "e",
    },
    ListKindSpec {
        kind: KIND_SIMPLE_GROUPS,
        name: "Simple Groups",
        short_name: "Groups",
        description: "Joined NIP-29 relay-hosted groups",
        category: ListCategory::Interests,
        is_singleton: true,
        supports_private_items: true,
        supports_stealth: false,
        primary_item_tag: "group",
    },
    ListKindSpec {
        kind: KIND_BOOKMARKS,
        name: "Bookmarks",
        short_name: "Bookmarks",
        description: "Your default saved posts and articles",
        category: ListCategory::Saved,
        is_singleton: true,
        supports_private_items: true,
        supports_stealth: false,
        primary_item_tag: "e",
    },
    ListKindSpec {
        kind: KIND_PINNED_NOTES,
        name: "Pinned Notes",
        short_name: "Pinned",
        description: "Notes highlighted at the top of your profile",
        category: ListCategory::Saved,
        is_singleton: true,
        supports_private_items: false,
        supports_stealth: false,
        primary_item_tag: "e",
    },
    ListKindSpec {
        kind: NAMED_BOOKMARKS,
        name: "Bookmark Set",
        short_name: "Bookmarks",
        description: "Named collections of saved notes, articles, and links",
        category: ListCategory::Saved,
        is_singleton: false,
        supports_private_items: true,
        supports_stealth: true,
        primary_item_tag: "e",
    },
    ListKindSpec {
        kind: NAMED_CURATIONS,
        name: "Article & Recipe Curation",
        short_name: "Curations",
        description: "Shareable bundles of articles, recipes, or packs",
        category: ListCategory::Saved,
        is_singleton: false,
        supports_private_items: true,
        supports_stealth: true,
        primary_item_tag: "a",
    },
    ListKindSpec {
        kind: KIND_VIDEO_CURATION,
        name: "Video Playlist",
        short_name: "Videos",
        description: "Curated sets of videos and shorts",
        category: ListCategory::Saved,
        is_singleton: false,
        supports_private_items: true,
        supports_stealth: true,
        primary_item_tag: "e",
    },
    ListKindSpec {
        kind: KIND_PICTURE_CURATION,
        name: "Picture Set",
        short_name: "Pictures",
        description: "Curated collections of photos",
        category: ListCategory::Saved,
        is_singleton: false,
        supports_private_items: true,
        supports_stealth: true,
        primary_item_tag: "e",
    },
    ListKindSpec {
        kind: KIND_MUTE_LIST,
        name: "Personal Mute List",
        short_name: "Mute List",
        description: "Muted accounts, threads, hashtags, and hidden words",
        category: ListCategory::Safety,
        is_singleton: true,
        supports_private_items: true,
        supports_stealth: false,
        primary_item_tag: "p",
    },
    ListKindSpec {
        kind: KIND_MUTE_SET,
        name: "Shareable Mute Set",
        short_name: "Mute Set",
        description: "Public hidden-word pack others can subscribe to",
        category: ListCategory::Safety,
        is_singleton: false,
        supports_private_items: false,
        supports_stealth: false,
        primary_item_tag: "word",
    },
    ListKindSpec {
        kind: KIND_SUBSCRIBED_MUTE_SETS,
        name: "Subscribed Mute Sets",
        short_name: "Subscriptions",
        description: "Private encrypted list of subscribed 30029 mute sets",
        category: ListCategory::Safety,
        is_singleton: true,
        supports_private_items: true,
        supports_stealth: false,
        primary_item_tag: "a",
    },
    ListKindSpec {
        kind: NAMED_RELAYS,
        name: "Relay Set",
        short_name: "Relays",
        description: "Named groups of relays for topic feeds or regional discovery",
        category: ListCategory::RelaysAndEmoji,
        is_singleton: false,
        supports_private_items: true,
        supports_stealth: true,
        primary_item_tag: "relay",
    },
    ListKindSpec {
        kind: KIND_FAVORITE_RELAYS,
        name: "Favorite Relays",
        short_name: "Favorites",
        description: "Pinned relay feeds shown across discovery switchers",
        category: ListCategory::RelaysAndEmoji,
        is_singleton: true,
        supports_private_items: true,
        supports_stealth: false,
        primary_item_tag: "relay",
    },
    ListKindSpec {
        kind: KIND_PRIVATE_OUTBOX,
        name: "Private Outbox Relays",
        short_name: "Private Outbox",
        description: "Personal relays used for encrypted lists, drafts, and sync",
        category: ListCategory::RelaysAndEmoji,
        is_singleton: true,
        supports_private_items: true,
        supports_stealth: false,
        primary_item_tag: "relay",
    },
    ListKindSpec {
        kind: KIND_SEARCH_RELAYS,
        name: "Search Relays",
        short_name: "Search",
        description: "NIP-50 search relays queried for global search",
        category: ListCategory::RelaysAndEmoji,
        is_singleton: true,
        supports_private_items: true,
        supports_stealth: false,
        primary_item_tag: "relay",
    },
    ListKindSpec {
        kind: KIND_BLOCKED_RELAYS,
        name: "Blocked Relays",
        short_name: "Blocked",
        description: "Relays your client refuses to connect to",
        category: ListCategory::RelaysAndEmoji,
        is_singleton: true,
        supports_private_items: true,
        supports_stealth: false,
        primary_item_tag: "relay",
    },
    ListKindSpec {
        kind: KIND_DM_RELAYS,
        name: "DM Inbox Relays",
        short_name: "DM Relays",
        description: "NIP-17 inbox relays where others send encrypted direct messages",
        category: ListCategory::RelaysAndEmoji,
        is_singleton: true,
        supports_private_items: false,
        supports_stealth: false,
        primary_item_tag: "relay",
    },
    ListKindSpec {
        kind: KIND_GOOD_WIKI_RELAYS,
        name: "Wiki Relays",
        short_name: "Wiki Relays",
        description: "Preferred relays for fetching NIP-54 wiki entries",
        category: ListCategory::RelaysAndEmoji,
        is_singleton: true,
        supports_private_items: false,
        supports_stealth: false,
        primary_item_tag: "relay",
    },
    ListKindSpec {
        kind: KIND_USER_EMOJIS,
        name: "Saved Emojis",
        short_name: "Emojis",
        description: "Your NIP-30 custom emoji packs and shortcuts",
        category: ListCategory::RelaysAndEmoji,
        is_singleton: true,
        supports_private_items: true,
        supports_stealth: false,
        primary_item_tag: "emoji",
    },
    ListKindSpec {
        kind: KIND_EMOJI_SET,
        name: "Emoji Pack",
        short_name: "Emoji Pack",
        description: "Shareable set of custom NIP-30 emojis",
        category: ListCategory::RelaysAndEmoji,
        is_singleton: false,
        supports_private_items: false,
        supports_stealth: false,
        primary_item_tag: "emoji",
    },
];

/// Look up full specification metadata for a list kind.
pub fn list_kind_spec(kind: u16) -> Option<&'static ListKindSpec> {
    LIST_KIND_SPECS.iter().find(|s| s.kind == kind)
}

/// Categorize any list kind into one of the 5 Control Center tabs.
pub fn list_category_for_kind(kind: u16) -> ListCategory {
    list_kind_spec(kind)
        .map(|s| s.category)
        .unwrap_or(ListCategory::Saved)
}

/// Whether `kind` is a replaceable singleton (`10000..=19999`) rather than a named set (`30000..=39999`).
pub const fn is_singleton_list_kind(kind: u16) -> bool {
    kind >= 10000 && kind < 20000
}

/// Whether `kind` is an addressable set (`30000..=39999`).
pub const fn is_addressable_list_kind(kind: u16) -> bool {
    kind >= 30000 && kind < 40000
}

/// Get human-readable list type name from kind
pub fn get_list_type_name(kind: u16) -> &'static str {
    list_kind_spec(kind)
        .map(|s| s.short_name)
        .unwrap_or("Custom")
}

/// Legacy text glyph helper retained for backward compatibility; new UI should render SVG icons.
pub fn get_list_icon(kind: u16) -> &'static str {
    match kind {
        INTEREST_LIST | INTEREST_SET => "🏷️",
        NAMED_PEOPLE => "👥",
        NAMED_RELAYS => "🔗",
        NAMED_BOOKMARKS => "🔖",
        NAMED_CURATIONS => "📚",
        _ => "📋",
    }
}

/// Get the count of items in a list.
/// Counts tags with item tag names (`p`, `e`, `t`, `a`, `relay`, `r`, `word`, `emoji`, `group`).
pub fn get_item_count(tags: &[nostr::event::Tag]) -> usize {
    tags.iter()
        .filter(|tag| {
            matches!(
                tag.kind(),
                "p" | "e" | "t" | "a" | "relay" | "r" | "word" | "emoji" | "group"
            )
        })
        .count()
}

/// Count item entries in raw tag arrays (e.g. decrypted NIP-51 private tags or NBIP-04 Stealth lists).
pub fn count_raw_item_tags(tags: &[Vec<String>]) -> usize {
    tags.iter()
        .filter(|arr| {
            arr.first().is_some_and(|k| {
                matches!(
                    k.as_str(),
                    "p" | "e" | "t" | "a" | "relay" | "r" | "word" | "emoji" | "group"
                )
            })
        })
        .count()
}

/// Get the count of 'p' tags (people) in a list
pub fn get_p_tag_count(tags: &[nostr::event::Tag]) -> usize {
    tags.iter().filter(|tag| tag.kind() == "p").count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_list_type_names() {
        assert_eq!(get_list_type_name(INTEREST_LIST), "Interests");
        assert_eq!(get_list_type_name(INTEREST_SET), "Interests");
        assert_eq!(get_list_type_name(NAMED_PEOPLE), "People");
        assert_eq!(get_list_type_name(NAMED_RELAYS), "Relays");
        assert_eq!(get_list_type_name(NAMED_BOOKMARKS), "Bookmarks");
        assert_eq!(get_list_type_name(NAMED_CURATIONS), "Curations");
        assert_eq!(get_list_type_name(KIND_MUTE_SET), "Mute Set");
        assert_eq!(get_list_type_name(KIND_SUBSCRIBED_MUTE_SETS), "Subscriptions");
        assert_eq!(get_list_type_name(12345), "Custom");
    }

    #[test]
    fn test_list_categories_and_singleton_flags() {
        assert_eq!(list_category_for_kind(NAMED_PEOPLE), ListCategory::People);
        assert_eq!(list_category_for_kind(INTEREST_SET), ListCategory::Interests);
        assert_eq!(list_category_for_kind(NAMED_BOOKMARKS), ListCategory::Saved);
        assert_eq!(list_category_for_kind(KIND_MUTE_SET), ListCategory::Safety);
        assert_eq!(
            list_category_for_kind(KIND_PRIVATE_OUTBOX),
            ListCategory::RelaysAndEmoji
        );
        assert!(is_singleton_list_kind(KIND_MUTE_LIST));
        assert!(!is_singleton_list_kind(NAMED_PEOPLE));
        assert!(is_addressable_list_kind(NAMED_PEOPLE));
    }

    #[test]
    fn test_list_icons() {
        assert_eq!(get_list_icon(INTEREST_LIST), "🏷️");
        assert_eq!(get_list_icon(INTEREST_SET), "🏷️");
        assert_eq!(get_list_icon(NAMED_PEOPLE), "👥");
        assert_eq!(get_list_icon(NAMED_RELAYS), "🔗");
        assert_eq!(get_list_icon(NAMED_BOOKMARKS), "🔖");
        assert_eq!(get_list_icon(NAMED_CURATIONS), "📚");
        assert_eq!(get_list_icon(12345), "📋");
    }
}
