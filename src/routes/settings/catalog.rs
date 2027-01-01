//! Declarative, searchable catalog of all `/settings` destinations and controls.
//!
//! Pure, zero-DOM module driving:
//! - Desktop left category rail (`SettingsCategory::ALL`)
//! - Mobile/tablet Categorized Settings Hub
//! - Live cross-category word-prefix search (`filter_settings_catalog`)
//! - Grounded context summary for the `QuickAiDrawer` zero-result fallback.

use nostrblue_protocol::CompactSortExt;
use crate::components::SettingsTone;
use crate::routes::Route;

/// The 8 top-level categories in the unified `/settings` architecture.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SettingsCategory {
    Account,
    Appearance,
    Notifications,
    Payments,
    TrustSafety,
    RelaysPrivacy,
    Apps,
    System,
}

impl SettingsCategory {
    pub const ALL: [Self; 8] = [
        Self::Account,
        Self::Appearance,
        Self::Notifications,
        Self::Payments,
        Self::TrustSafety,
        Self::RelaysPrivacy,
        Self::Apps,
        Self::System,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::Account => "account",
            Self::Appearance => "appearance",
            Self::Notifications => "notifications",
            Self::Payments => "payments",
            Self::TrustSafety => "trust-safety",
            Self::RelaysPrivacy => "relays-privacy",
            Self::Apps => "apps",
            Self::System => "system",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Account => "Account & Security",
            Self::Appearance => "Appearance & Navigation",
            Self::Notifications => "Notifications & Alerts",
            Self::Payments => "Payments & Wallets",
            Self::TrustSafety => "Web of Trust & Safety",
            Self::RelaysPrivacy => "Relays & Privacy",
            Self::Apps => "Media, Sites & Apps",
            Self::System => "Storage, Sync & System",
        }
    }

    pub fn short_title(self) -> &'static str {
        match self {
            Self::Account => "Account",
            Self::Appearance => "Appearance",
            Self::Notifications => "Notifications",
            Self::Payments => "Payments",
            Self::TrustSafety => "Trust & Safety",
            Self::RelaysPrivacy => "Relays & Privacy",
            Self::Apps => "Apps & Media",
            Self::System => "Sync & System",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Account => "Identity, keys, saved accounts, recovery backup, and Proof of Work",
            Self::Appearance => "Theme, language, + Create menu, sidebar, reactions, and units",
            Self::Notifications => "Feed audience, encrypted read sync, OS alerts, and quiet hours",
            Self::Payments => {
                if cfg!(all(feature = "scruple", feature = "bch")) {
                    "Bitcoin, Bitcoin Cash & Scruple providers, priority order, currency, and funding key"
                } else if cfg!(feature = "bch") {
                    "Bitcoin & Bitcoin Cash providers, priority order, currency, and funding key"
                } else if cfg!(feature = "scruple") {
                    "Bitcoin & Scruple providers, priority order, currency, and funding key"
                } else if cfg!(all(feature = "cashu", feature = "spark")) {
                    "Bitcoin providers (Spark, Cashu, NWC, QR), priority order, currency, and funding key"
                } else if cfg!(feature = "cashu") {
                    "Bitcoin providers (Cashu, NWC, QR), priority order, currency, and funding key"
                } else if cfg!(feature = "spark") {
                    "Bitcoin providers (Spark, NWC, QR), priority order, currency, and funding key"
                } else {
                    "Bitcoin providers (NWC, QR), priority order, and display currency"
                }
            }
            Self::TrustSafety => "Web of Trust threshold, NIP-85 providers, content warnings, and mutes",
            Self::RelaysPrivacy => "NIP-65 & DM relays, NIP-42 auth, link previews, and Tor proxy",
            Self::Apps => "Blossom storage, Sites sandbox, AI providers, Maps, and Nests",
            Self::System => "Negentropy sync, offline downloads, build info, and account deletion",
        }
    }

    pub fn tone(self) -> SettingsTone {
        match self {
            Self::Account => SettingsTone::Primary,
            Self::Appearance => SettingsTone::Violet,
            Self::Notifications => SettingsTone::Primary,
            Self::Payments => SettingsTone::Amber,
            Self::TrustSafety => SettingsTone::Emerald,
            Self::RelaysPrivacy => SettingsTone::Cyan,
            Self::Apps => SettingsTone::Violet,
            Self::System => SettingsTone::Neutral,
        }
    }

    pub fn primary_route(self) -> Route {
        match self {
            Self::Account => Route::SettingsAccount {},
            Self::Appearance => Route::SettingsAppearance {},
            Self::Notifications => Route::SettingsNotifications {},
            Self::Payments => Route::SettingsPayments {},
            Self::TrustSafety => Route::SettingsTrust {},
            Self::RelaysPrivacy => Route::SettingsRelays {},
            Self::Apps => Route::SettingsApps {},
            Self::System => Route::SettingsSystem {},
        }
    }
}

/// One searchable setting destination across `/settings`.
#[derive(Clone, Debug, PartialEq)]
pub struct SettingsCatalogItem {
    pub id: &'static str,
    pub category: SettingsCategory,
    pub title: &'static str,
    pub subtitle: &'static str,
    pub keywords: &'static [&'static str],
    pub route: Route,
    pub requires_auth: bool,
}

/// Build the compile-time feature-gated catalog of all available settings.
pub fn build_settings_catalog() -> Vec<SettingsCatalogItem> {
    #[allow(unused_mut)]
    let mut items = vec![
        // 1. Account & Security
        SettingsCatalogItem {
            id: "account-keys",
            category: SettingsCategory::Account,
            title: "Account, Keys & Switcher",
            subtitle: "Public key (npub), private key export, saved accounts, and signer info",
            keywords: &[
                "npub", "nsec", "key", "keys", "login", "signer", "bunker", "nip-46", "nip-55",
                "amber", "accounts", "switch", "logout", "profile",
            ],
            route: Route::SettingsAccount {},
            requires_auth: false,
        },
        SettingsCatalogItem {
            id: "account-pow",
            category: SettingsCategory::Account,
            title: "Proof of Work (NIP-13)",
            subtitle: "Default mining difficulty attached to published events",
            keywords: &["pow", "proof", "work", "nip-13", "mining", "spam", "difficulty"],
            route: Route::SettingsAccount {},
            requires_auth: true,
        },
        SettingsCatalogItem {
            id: "account-vault-backup",
            category: SettingsCategory::Account,
            title: "Cloud Backup & Web Vault",
            subtitle: "Encrypted Drive backup and browser key vault protection",
            keywords: &["backup", "cloud", "drive", "vault", "passphrase", "recovery", "security"],
            route: Route::SettingsAccount {},
            requires_auth: true,
        },
        // 2. Appearance & Navigation
        SettingsCatalogItem {
            id: "appearance-theme",
            category: SettingsCategory::Appearance,
            title: "Theme & Color Mode",
            subtitle: "Switch between Light, Dark, and System appearance",
            keywords: &["theme", "dark", "light", "system", "mode", "color", "display", "ui"],
            route: Route::SettingsAppearance {},
            requires_auth: false,
        },
        SettingsCatalogItem {
            id: "appearance-language",
            category: SettingsCategory::Appearance,
            title: "Language & Locale",
            subtitle: "Choose interface language or follow browser/system locale",
            keywords: &["language", "locale", "i18n", "translation", "english", "spanish", "french"],
            route: Route::SettingsAppearance {},
            requires_auth: false,
        },
        SettingsCatalogItem {
            id: "appearance-navigation",
            category: SettingsCategory::Appearance,
            title: "Navigation, Sidebar & + Create Menu",
            subtitle: "Customize + launcher shortcuts, Fast Pass, and pinned sidebar rail",
            keywords: &[
                "sidebar", "create", "launcher", "menu", "fast", "pass", "shortcuts", "navigation",
                "context", "keystone",
            ],
            route: Route::SettingsAppearance {},
            requires_auth: false,
        },
        SettingsCatalogItem {
            id: "appearance-reactions",
            category: SettingsCategory::Appearance,
            title: "Default Reactions",
            subtitle: "Customize preferred reaction emojis synced via NIP-78",
            keywords: &["reactions", "emoji", "heart", "like", "nip-78", "nip-30"],
            route: Route::SettingsAppearance {},
            requires_auth: true,
        },
        SettingsCatalogItem {
            id: "appearance-units",
            category: SettingsCategory::Appearance,
            title: "Workout & Measurement Units",
            subtitle: "Auto, Metric (km/kg), or Imperial (mi/lb) display units",
            keywords: &["workout", "units", "metric", "imperial", "kilometers", "miles", "fitness"],
            route: Route::SettingsAppearance {},
            requires_auth: false,
        },
        // 3. Notifications & Alerts
        SettingsCatalogItem {
            id: "notifications-feed",
            category: SettingsCategory::Notifications,
            title: "Notifications Feed & Grouping",
            subtitle: "Default audience scope, split Following/Everyone tabs, and activity bursts",
            keywords: &[
                "notifications", "feed", "following", "everyone", "split", "grouping", "bundles",
                "reactions", "spam",
            ],
            route: Route::SettingsNotifications {},
            requires_auth: false,
        },
        SettingsCatalogItem {
            id: "notifications-os-alerts",
            category: SettingsCategory::Notifications,
            title: "Device Alerts, Quiet Hours & DND",
            subtitle: "OS/browser alerts, per-category toggles, minimum zap sats, quiet hours, and preview privacy",
            keywords: &[
                "alerts", "push", "os", "desktop", "browser", "permission", "dnd", "quiet",
                "hours", "mute", "lockscreen", "preview", "redact", "zaps", "sats", "dms",
                "calendar", "background", "android", "service",
            ],
            route: Route::SettingsNotifications {},
            requires_auth: false,
        },
        SettingsCatalogItem {
            id: "notifications-sync",
            category: SettingsCategory::Notifications,
            title: "Encrypted Notification Read Sync",
            subtitle: "Sync read state privately across devices inside encrypted NIP-78 preferences",
            keywords: &["sync", "read", "unread", "nip-78", "nip-44", "encrypted", "watermark"],
            route: Route::SettingsNotifications {},
            requires_auth: true,
        },
        SettingsCatalogItem {
            id: "messages-protocols",
            category: SettingsCategory::Notifications,
            title: "Messages, Protocols & Marmot Defaults",
            subtitle: "Toggle NIP-17, NIP-04, Marmot MLS, NIP-29 groups, NIP-28 channels, and disappearing timers",
            keywords: &[
                "messages", "dms", "marmot", "mls", "nip-17", "nip-04", "nip-29", "nip-28",
                "protocols", "inbox", "groups", "channels", "disappearing", "retention", "devices",
                "link", "previews", "encrypted",
            ],
            route: Route::SettingsMessages {},
            requires_auth: false,
        },
        // 4. Payments & Wallets
        SettingsCatalogItem {
            id: "payments-portal",
            category: SettingsCategory::Payments,
            title: "Payments & Wallets Portal",
            subtitle: if cfg!(feature = "spark") {
                "Bitcoin (Spark, Cashu, NWC, WebLN, QR), Bitcoin Cash, and Scruple providers, NIP-A3 PayTo, funding key, currency, and Mempool"
            } else {
                "Bitcoin (NWC, QR) providers, NIP-A3 PayTo, display currency, and Mempool"
            },
            keywords: if cfg!(feature = "spark") {
                &[
                    "payments", "wallets", "zap", "zaps", "lightning", "address", "lud16",
                    "spark", "breez", "bitcoin", "btc", "sats", "bitcoin cash", "bch",
                    "bitcoincash", "cashaddr", "scruple", "xsl", "grains", "providers", "nwc",
                    "nip-47", "webln", "cashu", "ecash", "mint", "qr", "mempool", "currency",
                    "usd", "eur", "funds", "phrase", "bip-39", "seed", "payto", "nip-a3",
                ]
            } else {
                &[
                    "payments", "wallets", "zap", "zaps", "lightning", "address", "lud16",
                    "bitcoin", "btc", "sats", "providers", "nwc", "nip-47", "qr", "mempool",
                    "currency", "usd", "eur", "payto", "nip-a3",
                ]
            },
            route: Route::SettingsPayments {},
            requires_auth: false,
        },
        // 5. Web of Trust & Safety
        SettingsCatalogItem {
            id: "trust-wot",
            category: SettingsCategory::TrustSafety,
            title: "Web of Trust & Score Threshold",
            subtitle: "Live 2-hop trust graph, score histogram, Brainstorm ranking, and NIP-85 providers",
            keywords: &[
                "wot", "web", "trust", "score", "threshold", "histogram", "brainstorm", "nip-85",
                "graperank", "attestations", "trusted", "assertions", "network", "hop",
            ],
            route: Route::SettingsTrust {},
            requires_auth: false,
        },
        SettingsCatalogItem {
            id: "safety-moderation",
            category: SettingsCategory::TrustSafety,
            title: "Content Safety & Anti-Spam",
            subtitle: "Sensitive content blur/show/hide (NIP-36), follow report warnings (NIP-56), and anti-spam",
            keywords: &[
                "safety", "moderation", "sensitive", "nsfw", "blur", "hide", "nip-36", "nip-56",
                "reports", "spam", "anti-spam", "warnings", "content",
            ],
            route: Route::SettingsSafety {},
            requires_auth: false,
        },
        SettingsCatalogItem {
            id: "safety-blocklist",
            category: SettingsCategory::TrustSafety,
            title: "Blocked Users",
            subtitle: "View and unblock accounts in your NIP-51 mute list",
            keywords: &["blocked", "blocklist", "block", "users", "nip-51", "ban", "unblock"],
            route: Route::SettingsBlocklist {},
            requires_auth: true,
        },
        SettingsCatalogItem {
            id: "safety-muted",
            category: SettingsCategory::TrustSafety,
            title: "Muted Posts & Hidden Words",
            subtitle: "Manage muted threads, filtered keywords, and subscribed mute sets",
            keywords: &["muted", "mute", "words", "hidden", "filter", "posts", "threads", "nip-51"],
            route: Route::SettingsMuted {},
            requires_auth: true,
        },
        // 6. Relays & Privacy
        SettingsCatalogItem {
            id: "relays-manage",
            category: SettingsCategory::RelaysPrivacy,
            title: "Relay Management & NIP-42 Auth",
            subtitle: "NIP-65 outbox/inbox relays, DM relays, search, blocked, NIP-42 auth rules, and live pool",
            keywords: &[
                "relays", "nip-65", "outbox", "inbox", "dm", "nip-17", "search", "indexer",
                "blocked", "local", "broadcast", "nip-42", "auth", "pool", "wss", "connected",
            ],
            route: Route::SettingsRelays {},
            requires_auth: false,
        },
        SettingsCatalogItem {
            id: "privacy-network",
            category: SettingsCategory::RelaysPrivacy,
            title: "Privacy, Link Previews & Tor Proxy",
            subtitle: "OpenGraph preview policy, SOCKS5/Tor proxy, NIP-89 client tag, and story view receipts",
            keywords: &[
                "privacy", "network", "tor", "socks5", "onion", "proxy", "ip", "opengraph",
                "link", "preview", "previews", "client", "tag", "nip-89", "stories", "receipts",
            ],
            route: Route::SettingsPrivacy {},
            requires_auth: false,
        },
        // 7. Media, Sites & Apps
        SettingsCatalogItem {
            id: "apps-blossom",
            category: SettingsCategory::Apps,
            title: "Media & Blossom Storage",
            subtitle: "Priority Blossom servers, BUD-05 optimization, auto-mirror, and local media cache",
            keywords: &[
                "media", "blossom", "bud", "upload", "servers", "mirror", "images", "video",
                "storage", "nip-b7",
            ],
            route: Route::SettingsApps {},
            requires_auth: false,
        },
        SettingsCatalogItem {
            id: "apps-sites",
            category: SettingsCategory::Apps,
            title: "Sites, Napplets & Sandbox",
            subtitle: "Verified offline blob cache and per-site NIP-07/NIP-5D permissions",
            keywords: &["sites", "nsite", "napplets", "sandbox", "permissions", "cache", "nip-5a"],
            route: Route::SettingsApps {},
            requires_auth: false,
        },
        SettingsCatalogItem {
            id: "apps-maps",
            category: SettingsCategory::Apps,
            title: "Maps & Location Preferences",
            subtitle: "Map tile style, offline regions, and location display options",
            keywords: &["maps", "map", "tiles", "location", "places", "gps"],
            route: Route::SettingsApps {},
            requires_auth: false,
        },
        // 8. Storage, Sync & System
        SettingsCatalogItem {
            id: "system-negentropy",
            category: SettingsCategory::System,
            title: "Negentropy Sync, Relay Move & JSONL Backup (NIP-77)",
            subtitle: "Bidirectional NIP-77 sync, move events between relays, local loopback relay sync, and JSONL export",
            keywords: &[
                "negentropy", "sync", "nip-77", "interval", "reconcile", "background",
                "bidirectional", "move", "migrate", "local", "loopback", "jsonl", "export",
                "backup", "portability",
            ],
            route: Route::SettingsSystem {},
            requires_auth: true,
        },
        SettingsCatalogItem {
            id: "system-list-backups",
            category: SettingsCategory::System,
            title: "List Backup & Conflict Guard",
            subtitle: "Restore previous signed snapshots of Contacts, Mutes, Relays, Bookmarks, DM Inbox, and Blossom lists",
            keywords: &[
                "backup", "list", "contacts", "follows", "mute", "relays", "bookmarks",
                "blossom", "restore", "snapshot", "conflict", "guard", "recovery", "history",
            ],
            route: Route::SettingsSystem {},
            requires_auth: true,
        },
        SettingsCatalogItem {
            id: "system-devtools",
            category: SettingsCategory::System,
            title: "Developer Tools & Protocol Inspector",
            subtitle: "Active subscriptions inspector, NIP-19 TLV decoder, Kind & raw JSON viewer, and Relay REQ/COUNT console",
            keywords: &[
                "devtools", "developer", "inspector", "subscriptions", "eose", "nip-19",
                "tlv", "npub", "nevent", "naddr", "kind", "json", "console", "req", "count",
                "nip-45", "debug", "diagnostics",
            ],
            route: Route::SettingsSystem {},
            requires_auth: false,
        },
        SettingsCatalogItem {
            id: "system-about",
            category: SettingsCategory::System,
            title: "About, Diagnostics & Legal",
            subtitle: "App version, platform build info, NIP specifications, terms, and privacy policy",
            keywords: &["about", "version", "build", "terms", "legal", "nips", "specs", "info"],
            route: Route::SettingsSystem {},
            requires_auth: false,
        },
        SettingsCatalogItem {
            id: "system-danger",
            category: SettingsCategory::System,
            title: "Danger Zone — Delete Account (NIP-62)",
            subtitle: "Broadcast a NIP-62 vanish request across relays and clear local credentials",
            keywords: &["delete", "vanish", "nip-62", "danger", "erase", "remove", "account"],
            route: Route::SettingsSystem {},
            requires_auth: true,
        },
    ];

    #[cfg(feature = "mostro")]
    items.push(SettingsCatalogItem {
        id: "payments-mostro",
        category: SettingsCategory::Payments,
        title: "Mostro P2P Exchange",
        subtitle: "P2P trade keys, privacy mode, daemon selection, Scruple XSL, solver keys, and mnemonic backup",
        keywords: &[
            "mostro", "p2p", "trade", "trades", "exchange", "daemon", "escrow", "mnemonic",
            "reputation", "solver", "dispute", "bond", "xsl", "scruple",
        ],
        route: Route::SettingsMostro {},
        requires_auth: false,
    });

    #[cfg(feature = "ai_chat")]
    items.push(SettingsCatalogItem {
        id: "apps-ai",
        category: SettingsCategory::Apps,
        title: "AI Providers & Models",
        subtitle: "Configure BYOK providers, API keys, local models, and chat persistence",
        keywords: &["ai", "llm", "chat", "models", "providers", "api", "byok", "ppq", "routstr"],
        route: Route::SettingsAi {},
        requires_auth: false,
    });

    #[cfg(feature = "scripture")]
    items.push(SettingsCatalogItem {
        id: "appearance-faith",
        category: SettingsCategory::Appearance,
        title: "Faith & Scripture Reader",
        subtitle: "Enable Bible / Quran study tools, sidebar label, and default landing tab",
        keywords: &["faith", "scripture", "bible", "quran", "verse", "study", "highlights"],
        route: Route::SettingsAppearance {},
        requires_auth: false,
    });

    #[cfg(feature = "nests")]
    items.push(SettingsCatalogItem {
        id: "apps-nests",
        category: SettingsCategory::Apps,
        title: "Audio & Nests Servers (Kind 10112)",
        subtitle: "MoQ audio relays and auth servers for live NIP-53 Nests audio rooms",
        keywords: &["nests", "audio", "moq", "voice", "rooms", "live", "10112", "nip-53"],
        route: Route::NestServers {},
        requires_auth: false,
    });

    #[cfg(feature = "code_hosting")]
    items.push(SettingsCatalogItem {
        id: "apps-code",
        category: SettingsCategory::Apps,
        title: "Code & Git Preferences",
        subtitle: "Git relays, repository defaults, and developer hosting settings",
        keywords: &["code", "git", "repositories", "repos", "nip-34", "developer", "grasp"],
        route: Route::CodeSettings {},
        requires_auth: false,
    });

    #[cfg(feature = "native")]
    items.push(SettingsCatalogItem {
        id: "system-downloads",
        category: SettingsCategory::System,
        title: "Offline Downloads & Storage",
        subtitle: "On-device podcasts, music cache limits, and auto-download rules",
        keywords: &["downloads", "offline", "podcasts", "music", "storage", "disk", "cache"],
        route: Route::SettingsDownloads {},
        requires_auth: false,
    });

    items
}

fn tokenize_words(input: &str) -> Vec<String> {
    input
        .split(|c: char| !c.is_alphanumeric() && c != '-')
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .collect()
}

/// Filter catalog items using strict word-prefix matching so `"tor"` matches
/// `"SOCKS5 / Tor Proxy"` without false-matching substrings like `"history"`.
///
/// Ranks title prefix hits ahead of subtitle/keyword hits.
pub fn filter_settings_catalog(
    items: &[SettingsCatalogItem],
    query: &str,
) -> Vec<SettingsCatalogItem> {
    let tokens = tokenize_words(query);
    if tokens.is_empty() {
        return items.to_vec();
    }

    let mut scored: Vec<(u8, usize, SettingsCatalogItem)> = Vec::new();
    for (idx, item) in items.iter().enumerate() {
        let title_words = tokenize_words(item.title);
        let subtitle_words = tokenize_words(item.subtitle);
        let cat_words = tokenize_words(item.category.title());

        let mut all_match = true;
        let mut title_hits = 0u8;

        for tok in &tokens {
            let in_title = title_words.iter().any(|w| w.starts_with(tok));
            if in_title {
                title_hits = title_hits.saturating_add(1);
                continue;
            }
            let in_keywords = item
                .keywords
                .iter()
                .any(|kw| kw.to_ascii_lowercase().starts_with(tok));
            let in_subtitle = subtitle_words.iter().any(|w| w.starts_with(tok));
            let in_cat = cat_words.iter().any(|w| w.starts_with(tok));
            if !(in_keywords || in_subtitle || in_cat) {
                all_match = false;
                break;
            }
        }

        if all_match {
            scored.push((title_hits, idx, item.clone()));
        }
    }

    scored.sort_compact_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    scored.into_iter().map(|(_, _, item)| item).collect()
}

/// Compact summary of available settings categories for AI assistant grounding.
#[cfg(feature = "ai_chat")]
pub fn ai_grounding_summary(items: &[SettingsCatalogItem]) -> String {
    let mut out = String::from("Available nostr.blue Settings areas:\n");
    for item in items {
        out.push_str(&format!(
            "- {} ({}): {}\n",
            item.title,
            item.category.title(),
            item.subtitle
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_prefix_search_avoids_substring_false_positives() {
        let items = build_settings_catalog();
        let tor_hits = filter_settings_catalog(&items, "tor");
        assert!(
            tor_hits.iter().any(|i| i.id == "privacy-network"),
            "expected 'tor' to match Privacy & Tor Proxy"
        );
        // Should not match unrelated items whose words only contain 'tor' mid-word.
        assert!(
            !tor_hits.iter().any(|i| i.id == "appearance-theme"),
            "unrelated theme card should not match 'tor'"
        );
    }

    #[test]
    fn multi_token_search_matches_nip_and_plain_language_queries() {
        let items = build_settings_catalog();

        let qh = filter_settings_catalog(&items, "quiet hours");
        assert_eq!(qh.len(), 1);
        assert_eq!(qh[0].id, "notifications-os-alerts");

        let nip42 = filter_settings_catalog(&items, "nip-42 auth");
        assert!(nip42.iter().any(|i| i.id == "relays-manage"));

        let wot = filter_settings_catalog(&items, "wot score");
        assert!(wot.iter().any(|i| i.id == "trust-wot"));

        let none = filter_settings_catalog(&items, "zzzznonexistent");
        assert!(none.is_empty());

        let spark_hits = filter_settings_catalog(&items, "spark");
        assert_eq!(
            spark_hits.iter().any(|i| i.id == "payments-portal"),
            cfg!(feature = "spark")
        );
    }

    #[test]
    fn payments_category_description_respects_feature_gates() {
        let desc = SettingsCategory::Payments.description().to_ascii_lowercase();
        assert_eq!(desc.contains("bitcoin cash"), cfg!(feature = "bch"));
        assert_eq!(desc.contains("scruple"), cfg!(feature = "scruple"));
        assert_eq!(
            desc.contains("funding key"),
            cfg!(any(
                feature = "cashu",
                feature = "spark",
                feature = "bch",
                feature = "scruple"
            ))
        );
        if !cfg!(feature = "cashu") {
            assert!(!desc.contains("cashu"));
        }
    }
}
