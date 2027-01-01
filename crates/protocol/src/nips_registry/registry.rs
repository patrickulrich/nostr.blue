//! Hardcoded registry of protocol specifications supported by nostr.blue.
//!
//! This is the single source of truth for the "Our Specs" tab on the `/nips`
//! page. Each entry maps to a route at `/nips/<route_id>` (or `/<naddr>` for
//! live `kind 30817` community specs) rendered by `nip_detail.rs`.
//!
//! Markdown/AsciiDoc bodies live in `assets/docs/nips/` and are bundled as
//! external Dioxus assets in `src/utils/nips_registry/registry.rs`, fetched
//! lazily on demand so documentation stays out of the compiled WASM binary.

/// The family of protocol specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpecType {
    /// Official Nostr Implementation Possibilities (`nostr-protocol/nips` + external drafts).
    Nip,
    /// Nostr Blue Improvement Possibilities — open specs/extensions pioneered by `nostr.blue`.
    Nbip,
    /// External community-authored specs implemented by `nostr.blue`.
    Community,
    /// Cashu NUTs (`cashubtc/nuts`).
    Nut,
    /// Blossom BUDs (`hzrd149/blossom`).
    Bud,
    /// Nostr Knowledge Base Implementation Possibilities (Silberengel / GitCitadel).
    Nkbip,
    /// Damus Improvement Proposals (`damus-io/dips`).
    Dip,
    /// Open Markets NIP-99 Marketplace Specification (`GammaMarkets/market-spec`).
    Market,
}

impl SpecType {
    /// Lowercase prefix used in route IDs (e.g. `"nip"`, `"nbip"`, `"community"`, `"nut"`).
    pub const fn prefix(self) -> &'static str {
        match self {
            SpecType::Nip => "nip",
            SpecType::Nbip => "nbip",
            SpecType::Community => "community",
            SpecType::Nut => "nut",
            SpecType::Bud => "bud",
            SpecType::Nkbip => "nkbip",
            SpecType::Dip => "dip",
            SpecType::Market => "market",
        }
    }

    /// Human-readable singular label shown in card badges.
    pub const fn label(self) -> &'static str {
        match self {
            SpecType::Nip => "NIP",
            SpecType::Nbip => "NBIP",
            SpecType::Community => "Community",
            SpecType::Nut => "NUT",
            SpecType::Bud => "BUD",
            SpecType::Nkbip => "NKBIP",
            SpecType::Dip => "DIP",
            SpecType::Market => "Market Spec",
        }
    }

    /// Plural label for filter chips.
    pub const fn label_plural(self) -> &'static str {
        match self {
            SpecType::Nip => "NIPs",
            SpecType::Nbip => "NBIPs",
            SpecType::Community => "Community",
            SpecType::Nut => "NUTs",
            SpecType::Bud => "BUDs",
            SpecType::Nkbip => "NKBIPs",
            SpecType::Dip => "DIPs",
            SpecType::Market => "Market",
        }
    }

    /// Parse a route-ID prefix back into a `SpecType`.
    pub fn from_prefix(prefix: &str) -> Option<Self> {
        match prefix {
            "nip" => Some(SpecType::Nip),
            "nbip" => Some(SpecType::Nbip),
            "community" => Some(SpecType::Community),
            "nut" => Some(SpecType::Nut),
            "bud" => Some(SpecType::Bud),
            "nkbip" => Some(SpecType::Nkbip),
            "dip" => Some(SpecType::Dip),
            "market" => Some(SpecType::Market),
            _ => None,
        }
    }
}

/// Lifecycle / upstream recommendation status for a supported specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpecStatus {
    /// Active standard specification.
    Active,
    /// Marked `unrecommended` upstream; supported for ecosystem compatibility.
    Unrecommended {
        /// Optional in-app route ID of the modern replacement (e.g. `"nip-17"`).
        replacement_route: Option<&'static str>,
        /// Short human-readable note explaining the replacement or compatibility role.
        note: &'static str,
    },
    /// External draft proposal not merged into `nostr-protocol/nips`.
    DraftExternal {
        /// Short provenance note surfaced on the spec detail page.
        note: &'static str,
    },
}

/// Canonical entry in the 8-spec NKBIP reference catalog.
///
/// Includes both the 6 NKBIPs supported in `nostr.blue` (`01`, `02`, `03`, `04`,
/// `06`, `08`) and the 2 reference-only specs (`05` JWT, `07` Blossom Piece
/// Indexes) so cross-links and callouts resolve cleanly to their live Nostr
/// events without promoting unsupported specs into `SUPPORTED_SPECS`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NkbipCatalogEntry {
    pub number: &'static str,
    pub title: &'static str,
    /// Kind of the spec event itself (`30817` NIPs on Nostr or `30818` NIP-54 Wiki).
    pub spec_kind: u16,
    /// Event kinds or tag/macro conventions defined by this spec.
    pub defines: &'static str,
    /// Verified big-endian NIP-19 `naddr` with primary relay hints (authored by Silberengel).
    pub naddr: &'static str,
    /// Live web mirror (`nostrhub.io/<naddr>` for 30817; `wikistr.imwald.eu/nkbip-XX` for 30818).
    pub web_mirror: &'static str,
    /// Whether this spec is implemented in `nostr.blue` and listed in `SUPPORTED_SPECS`.
    pub supported: bool,
}

/// Authoritative pubkey (hex) of Silberengel, maintainer of the NKBIP series.
#[cfg(test)]
pub const NKBIP_MAINTAINER_PUBKEY: &str =
    "fd208ee8c8f283780a9552896e4823cc9dc6bfd442063889577106940fd927c1";

/// Complete 8-entry NKBIP reference catalog (`nkbip-01` .. `nkbip-08`).
pub const NKBIP_CATALOG: &[NkbipCatalogEntry] = &[
    NkbipCatalogEntry {
        number: "01",
        title: "Curated Publications",
        spec_kind: 30817,
        defines: "30040, 30041",
        naddr: "naddr1qvzqqqrcvypzplfq3m5v3u5r0q9f255fdeyz8nyac6lagssx8zy4wugxjs8ajf7pqydhwumn8ghj7argv43kjarpv3jkctnwdaehgu339e3k7mgprfmhxue69uhhg6r9vehhyetnwshxummnw3erztnrdaksqzrwdd3xjupdxqcs64z8m4",
        web_mirror: "https://nostrhub.io/naddr1qvzqqqrcvypzplfq3m5v3u5r0q9f255fdeyz8nyac6lagssx8zy4wugxjs8ajf7pqydhwumn8ghj7argv43kjarpv3jkctnwdaehgu339e3k7mgprfmhxue69uhhg6r9vehhyetnwshxummnw3erztnrdaksqzrwdd3xjupdxqcs64z8m4",
        supported: true,
    },
    NkbipCatalogEntry {
        number: "02",
        title: "Vector Embeddings",
        spec_kind: 30818,
        defines: "1987",
        naddr: "naddr1qvzqqqrcvgpzplfq3m5v3u5r0q9f255fdeyz8nyac6lagssx8zy4wugxjs8ajf7pqydhwumn8ghj7argv43kjarpv3jkctnwdaehgu339e3k7mgprfmhxue69uhhg6r9vehhyetnwshxummnw3erztnrdaksqzrwdd3xjupdxqeq59xef0",
        web_mirror: "https://wikistr.imwald.eu/nkbip-02",
        supported: true,
    },
    NkbipCatalogEntry {
        number: "03",
        title: "Citations",
        spec_kind: 30817,
        defines: "30, 31, 32, 33",
        naddr: "naddr1qvzqqqrcvypzplfq3m5v3u5r0q9f255fdeyz8nyac6lagssx8zy4wugxjs8ajf7pqydhwumn8ghj7argv43kjarpv3jkctnwdaehgu339e3k7mgprfmhxue69uhhg6r9vehhyetnwshxummnw3erztnrdaksqzrwdd3xjupdxqes4gdasn",
        web_mirror: "https://nostrhub.io/naddr1qvzqqqrcvypzplfq3m5v3u5r0q9f255fdeyz8nyac6lagssx8zy4wugxjs8ajf7pqydhwumn8ghj7argv43kjarpv3jkctnwdaehgu339e3k7mgprfmhxue69uhhg6r9vehhyetnwshxummnw3erztnrdaksqzrwdd3xjupdxqes4gdasn",
        supported: true,
    },
    NkbipCatalogEntry {
        number: "04",
        title: "Directories (Public/Private)",
        spec_kind: 30817,
        defines: "30045",
        naddr: "naddr1qvzqqqrcvypzplfq3m5v3u5r0q9f255fdeyz8nyac6lagssx8zy4wugxjs8ajf7pqydhwumn8ghj7argv43kjarpv3jkctnwdaehgu339e3k7mgprfmhxue69uhhg6r9vehhyetnwshxummnw3erztnrdaksqzrwdd3xjupdxq6q385zc2",
        web_mirror: "https://nostrhub.io/naddr1qvzqqqrcvypzplfq3m5v3u5r0q9f255fdeyz8nyac6lagssx8zy4wugxjs8ajf7pqydhwumn8ghj7argv43kjarpv3jkctnwdaehgu339e3k7mgprfmhxue69uhhg6r9vehhyetnwshxummnw3erztnrdaksqzrwdd3xjupdxq6q385zc2",
        supported: true,
    },
    NkbipCatalogEntry {
        number: "05",
        title: "JSON Web Token",
        spec_kind: 30818,
        defines: "13004",
        naddr: "naddr1qvzqqqrcvgpzplfq3m5v3u5r0q9f255fdeyz8nyac6lagssx8zy4wugxjs8ajf7pqyg8wumn8ghj7mn0wd68ytnhd9hx2qfrwaehxw309akk2unrw4e8jttjv4kxz7fwd9khwctvvshx2af0wfjkccteqqyxu6mzd9cz6vp48ngxle",
        web_mirror: "https://wikistr.imwald.eu/nkbip-05",
        supported: false,
    },
    NkbipCatalogEntry {
        number: "06",
        title: "Nostr MIME Types",
        spec_kind: 30818,
        defines: "m, M tags",
        naddr: "naddr1qvzqqqrcvgpzplfq3m5v3u5r0q9f255fdeyz8nyac6lagssx8zy4wugxjs8ajf7pqydhwumn8ghj7argv43kjarpv3jkctnwdaehgu339e3k7mgprfmhxue69uhhg6r9vehhyetnwshxummnw3erztnrdaksqzrwdd3xjupdxqmq2kcylr",
        web_mirror: "https://wikistr.imwald.eu/nkbip-06",
        supported: true,
    },
    NkbipCatalogEntry {
        number: "07",
        title: "Hierarchical Blossom Piece Indexes",
        spec_kind: 30817,
        defines: "32176",
        naddr: "naddr1qvzqqqrcvypzplfq3m5v3u5r0q9f255fdeyz8nyac6lagssx8zy4wugxjs8ajf7pqydhwumn8ghj7argv43kjarpv3jkctnwdaehgu339e3k7mgprfmhxue69uhhg6r9vehhyetnwshxummnw3erztnrdaksqzrwdd3xjupdxqmstmnqxl",
        web_mirror: "https://nostrhub.io/naddr1qvzqqqrcvypzplfq3m5v3u5r0q9f255fdeyz8nyac6lagssx8zy4wugxjs8ajf7pqydhwumn8ghj7argv43kjarpv3jkctnwdaehgu339e3k7mgprfmhxue69uhhg6r9vehhyetnwshxummnw3erztnrdaksqzrwdd3xjupdxqmstmnqxl",
        supported: false,
    },
    NkbipCatalogEntry {
        number: "08",
        title: "Book Wikilinks",
        spec_kind: 30818,
        defines: "book:: macro",
        naddr: "naddr1qvzqqqrcvgpzplfq3m5v3u5r0q9f255fdeyz8nyac6lagssx8zy4wugxjs8ajf7pqyg8wumn8ghj7mn0wd68ytnhd9hx2qqgde4ky6ts95crsqvteze",
        web_mirror: "https://wikistr.imwald.eu/nkbip-08",
        supported: true,
    },
];

/// Look up an entry in the 8-spec NKBIP catalog by number (e.g. `"05"`, `"07"`).
pub fn find_nkbip_catalog(number: &str) -> Option<&'static NkbipCatalogEntry> {
    NKBIP_CATALOG
        .iter()
        .find(|entry| entry.number.eq_ignore_ascii_case(number))
}

/// One supported specification entry.
///
/// `notes_file` names a local snapshot under `assets/docs/nips/` loaded lazily
/// when opening the spec detail page (or used as offline fallback for live
/// `naddr`-backed community specs).
///
/// `naddr` marks an external community spec whose primary text lives in a Nostr
/// addressable `kind 30817` event: `route_id()` returns the `naddr` so the
/// detail page fetches live content from relays first and falls back to
/// `notes_file` if relays are unavailable.
///
/// `event` records the live Nostr addressable event (`kind 30817` or `30818`)
/// for specs that render instantaneously from their bundled snapshot (NKBIPs
/// and published NBIPs) while exposing "Open Live Event" / "Check Relays for
/// Updates" actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SupportedSpec {
    pub spec_type: SpecType,
    /// Spec number or slug without prefix (e.g. `"01"`, `"C0"`, `"radio"`). Empty for Market.
    pub number: &'static str,
    pub title: &'static str,
    /// Related Nostr event kind numbers or tag/macro summary (searchable on `/nips`).
    pub kinds: Option<&'static str>,
    /// Upstream URL or repo base prefix; resolve via `canonical_upstream_url()`.
    pub upstream_url: &'static str,
    /// Filename under `assets/docs/nips/` (e.g. `"nip_01.md"`).
    pub notes_file: Option<&'static str>,
    /// Optional `naddr` of a relay-hosted community spec promoted to the supported grid.
    pub naddr: Option<&'static str>,
    /// Optional live Nostr `naddr` (`30817` / `30818`) for bundled specs (NKBIPs, NBIPs).
    pub event: Option<&'static str>,
    /// Lifecycle / upstream recommendation status (`Active`, `Unrecommended`, `DraftExternal`).
    pub status: SpecStatus,
    /// Optional concise `nostr.blue`-specific implementation notes rendered above the spec body.
    pub impl_notes: Option<&'static str>,
}

impl SupportedSpec {
    /// The route ID used in `Route::NipDetail { nip_id }` (or `Route::AddressViewer` when `naddr.is_some()`).
    pub fn route_id(&self) -> String {
        if let Some(naddr) = self.naddr {
            return naddr.to_string();
        }
        match self.spec_type {
            SpecType::Market => "market-spec".to_string(),
            _ => format!("{}-{}", self.spec_type.prefix(), self.number),
        }
    }

    /// Badge text shown on cards and detail headers (e.g. `"NIP-01"`, `"NBIP-01"`, `"Community"`, `"Market Spec"`).
    pub fn badge(&self) -> String {
        match self.spec_type {
            SpecType::Market => "Market Spec".to_string(),
            SpecType::Community => "Community".to_string(),
            _ => format!("{}-{}", self.spec_type.label(), self.number),
        }
    }

    /// Resolve the canonical upstream URL for this specific spec file (never a bare directory prefix).
    pub fn canonical_upstream_url(&self) -> Option<String> {
        if !self.upstream_url.is_empty() {
            if self.upstream_url == NIP_URL_BASE
                || self.upstream_url == NUT_URL_BASE
                || self.upstream_url == BUD_URL_BASE
                || self.upstream_url == DIP_URL_BASE
                || self.upstream_url == NBIP_URL_BASE
            {
                return Some(upstream_url_for(self.spec_type, self.number));
            }
            return Some(self.upstream_url.to_string());
        }
        if let Some(naddr) = self.naddr {
            return Some(format!("https://nostrhub.io/{naddr}"));
        }
        None
    }

    /// Whether this spec has an associated live Nostr event (`naddr` or `event`).
    pub const fn live_naddr(&self) -> Option<&'static str> {
        if let Some(n) = self.naddr {
            Some(n)
        } else {
            self.event
        }
    }

    /// Whether this spec is marked upstream-unrecommended.
    pub const fn is_legacy(&self) -> bool {
        matches!(self.status, SpecStatus::Unrecommended { .. })
    }

    /// Whether this spec is an external unmerged draft.
    pub const fn is_draft(&self) -> bool {
        matches!(self.status, SpecStatus::DraftExternal { .. })
    }
}

pub const NIP_URL_BASE: &str = "https://github.com/nostr-protocol/nips/blob/master/";
pub const NUT_URL_BASE: &str = "https://github.com/cashubtc/nuts/blob/main/";
pub const BUD_URL_BASE: &str = "https://github.com/hzrd149/blossom/blob/master/buds/";
pub const DIP_URL_BASE: &str = "https://github.com/damus-io/dips/blob/master/";
pub const NBIP_URL_BASE: &str =
    "https://github.com/patrickulrich/nostr.blue/blob/main/assets/docs/nips/";
pub const MARKET_SPEC_REPO_BASE: &str =
    "https://github.com/GammaMarkets/market-spec/blob/main/";
pub const MARKET_SPEC_FILE_URL: &str =
    "https://github.com/GammaMarkets/market-spec/blob/main/spec.md";

const PINBOARDS_LIVE_NADDR: &str = "naddr1qqyhq6twvfhkzunywvpzqr6k8l3vlhccpjcsgkrtjkrnx7dqc87ul0psr2qvsf2lx0g47quaqvzqqqrcvy6s9gd8";

const fn nip_entry(
    num: &'static str,
    title: &'static str,
    kinds: Option<&'static str>,
    notes_file: Option<&'static str>,
) -> SupportedSpec {
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: num,
        title,
        kinds,
        upstream_url: NIP_URL_BASE,
        notes_file,
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: None,
    }
}

const fn nut_entry(
    num: &'static str,
    title: &'static str,
    notes_file: Option<&'static str>,
    impl_notes: Option<&'static str>,
) -> SupportedSpec {
    SupportedSpec {
        spec_type: SpecType::Nut,
        number: num,
        title,
        kinds: None,
        upstream_url: NUT_URL_BASE,
        notes_file,
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes,
    }
}

const fn bud_entry(
    num: &'static str,
    title: &'static str,
    kinds: Option<&'static str>,
    notes_file: Option<&'static str>,
) -> SupportedSpec {
    SupportedSpec {
        spec_type: SpecType::Bud,
        number: num,
        title,
        kinds,
        upstream_url: BUD_URL_BASE,
        notes_file,
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: None,
    }
}

const fn dip_entry(
    num: &'static str,
    title: &'static str,
    kinds: Option<&'static str>,
    notes_file: Option<&'static str>,
) -> SupportedSpec {
    SupportedSpec {
        spec_type: SpecType::Dip,
        number: num,
        title,
        kinds,
        upstream_url: DIP_URL_BASE,
        notes_file,
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: None,
    }
}

/// All protocol specifications supported by `nostr.blue`.
///
/// Single source of truth for `/nips` ("Our Specs") and cross-spec link
/// resolution (`spec_links.rs`). Keep `README.md` support tables in sync.
pub const SUPPORTED_SPECS: &[SupportedSpec] = &[
    // --- Official NIPs (and external drafts) ---
    nip_entry("01", "Basic protocol", Some("0, 1"), Some("nip_01.md")),
    nip_entry("02", "Follow List", Some("3"), Some("nip_02.md")),
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "03",
        title: "OpenTimestamps Attestations for Events",
        kinds: Some("1040"),
        upstream_url: NIP_URL_BASE,
        notes_file: Some("nip_03.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Unrecommended {
            replacement_route: None,
            note: "Marked unrecommended upstream in 03.md pending an update for an event-id grinding edge case; supported in nostr.blue for interoperable Bitcoin-confirmed kind 1040 OpenTimestamps attestations.",
        },
        impl_notes: Some(
            "Pure-Rust OpenTimestamps calendar submission with local pending persistence, background /timestamp/<commitment> upgrade polling, Bitcoin-confirmed kind 1040 publication, and Mempool block-header verification in NoteCard and /attestations.",
        ),
    },
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "04",
        title: "Encrypted DM (legacy)",
        kinds: Some("4"),
        upstream_url: NIP_URL_BASE,
        notes_file: Some("nip_04.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Unrecommended {
            replacement_route: Some("nip-17"),
            note: "Legacy encrypted DMs; superseded by NIP-17 Gift-Wrapped Direct Messages.",
        },
        impl_notes: Some(
            "nostr.blue reads legacy NIP-04 DMs for backward compatibility and migrates new direct messages to NIP-17 (NIP-44 + NIP-59 gift wrap).",
        ),
    },
    nip_entry("05", "DNS Identifiers", None, Some("nip_05.md")),
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "06",
        title: "Key derivation from mnemonic",
        kinds: None,
        upstream_url: NIP_URL_BASE,
        notes_file: Some("nip_06.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Unrecommended {
            replacement_route: None,
            note: "Marked unrecommended upstream for Nostr social identities; nostr.blue generates Nostr identities via CSPRNG nsec + NIP-49 ncryptsec and retains BIP-32/BIP-44/BIP-84 HD derivation solely for self-custodial Funding Key wallets (BTC BIP-84 84'/0'/0', BCH BIP-44 44'/145'/0', Cashu P2PK 17375', Mostro P2P 38383', Spark 8797555').",
        },
        impl_notes: Some(
            "Self-contained BIP-32/BIP-84 HD wallet derivation in `nostrblue_protocol::wallet_keys` (zero `nostr/nip06` dependency); Nostr identity creation and Google Cloud Backup use `Keys::generate()` and NIP-49 `ncryptsec`.",
        ),
    },
    nip_entry("07", "Browser extension signing", None, Some("nip_07.md")),
    nip_entry("09", "Event Deletion", Some("5"), Some("nip_09.md")),
    nip_entry("10", "Text Notes and Threads", Some("1"), Some("nip_10.md")),
    nip_entry("11", "Relay Information Document", None, Some("nip_11.md")),
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "13",
        title: "Proof of Work",
        kinds: None,
        upstream_url: NIP_URL_BASE,
        notes_file: Some("nip_13.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "Supports per-post opt-in PoW difficulty alongside global defaults via a non-blocking background mining queue (`pow_queue`) with live ETA, cancel, and \"Send without PoW\" override.",
        ),
    },
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "14",
        title: "Subject tag",
        kinds: Some("1"),
        upstream_url: NIP_URL_BASE,
        notes_file: Some("nip_14.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "Renders kind 1 subject headers on NoteCard (deduplicated against the note body) and provides an optional subject input in NoteComposer.",
        ),
    },
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "15",
        title: "Nostr Marketplace",
        kinds: Some("30017, 30018, 30019, 30020, 1021, 1022"),
        upstream_url: NIP_URL_BASE,
        notes_file: Some("nip_15.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Unrecommended {
            replacement_route: Some("nip-99"),
            note: "Legacy marketplace protocol; nostr.blue renders NIP-15 stalls, products, and auctions read-only and uses NIP-99 / Open Markets for authoring.",
        },
        impl_notes: Some(
            "Read-only rendering and browsing of legacy stalls (30017), products (30018), curated marketplaces (30019), and auctions (30020 / 1021 / 1022) on /marketplace/legacy and inline embeds, with direct \"Message Seller\" (NIP-17 DM) support. New listings use NIP-99 & Market Spec.",
        ),
    },
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "17",
        title: "Private Direct Messages",
        kinds: Some("14, 15, 10050"),
        upstream_url: NIP_URL_BASE,
        notes_file: Some("nip_17.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "Strict NIP-59 anti-spoofing, unauthenticated kind 10050 inbox discovery, bounded remote-signer unwrap caps with inline decrypt retry, gift-wrapped private kind 5 deletion, multi-emoji/unreact reactions with NIP-30 custom emojis, kind 15 encrypted media (optional x-hash check, alt/fallback/summary/waveform), NIP-37 DM drafts, and in-conversation full-text search.",
        ),
    },
    nip_entry("18", "Reposts", Some("6, 16"), Some("nip_18.md")),
    nip_entry("19", "bech32 identifiers", None, Some("nip_19.md")),
    nip_entry("21", "nostr: URI scheme", None, Some("nip_21.md")),
    nip_entry("22", "Comments", Some("1111"), Some("nip_22.md")),
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "23",
        title: "Long-form Content",
        kinds: Some("30023, 30024"),
        upstream_url: NIP_URL_BASE,
        notes_file: Some("nip_23.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "Powers /articles with typography controls, scroll-spy ToC, NIP-84 highlights, and NIP-22 comments. Also carries Community Recipes (#nostrcooking / #zapcooking — see Community: Recipes).",
        ),
    },
    nip_entry("24", "Extra metadata fields", Some("0"), Some("nip_24.md")),
    nip_entry("25", "Reactions", Some("7, 17"), Some("nip_25.md")),
    nip_entry("27", "Text Note References", None, Some("nip_27.md")),
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "28",
        title: "Public Chat",
        kinds: Some("40, 41, 42, 43, 44"),
        upstream_url: NIP_URL_BASE,
        notes_file: Some("nip_28.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Unrecommended {
            replacement_route: Some("nip-29"),
            note: "Legacy unmoderated public chat channels; superseded by NIP-29 Relay-based Groups for moderated rooms.",
        },
        impl_notes: None,
    },
    nip_entry(
        "29",
        "Relay-based Groups",
        Some("9, 10, 11, 12, 9000-9022, 39000-39003"),
        Some("nip_29.md"),
    ),
    nip_entry("30", "Custom Emoji", Some("30030"), Some("nip_30.md")),
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "31",
        title: "Dealing with unknown event kinds",
        kinds: Some("alt tag"),
        upstream_url: NIP_URL_BASE,
        notes_file: Some("nip_31.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Unrecommended {
            replacement_route: None,
            note: "Marked unrecommended upstream, yet broadly emitted across clients so generic Nostr readers display a clear fallback summary for specialized kinds.",
        },
        impl_notes: Some(
            "nostr.blue emits concise NIP-31 alt tags across specialized event kinds and routes unrecognized event kinds in NoteCard to a safe UnknownKindCard displaying the alt summary, defining-spec lookup, content shape, and collapsible raw tags.",
        ),
    },
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "32",
        title: "Labeling",
        kinds: Some("1985"),
        upstream_url: NIP_URL_BASE,
        notes_file: Some("nip_32.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "Used for Ephemeral Stories discovery (dual-namespace #L tags for cross-client interoperability) and booklist / content classification without unsolicited feed filtering.",
        ),
    },
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "34",
        title: "Git stuff",
        kinds: Some("30617, 30618, 1617, 1618, 1619, 1621, 1622, 1630-1633, 10317"),
        upstream_url: NIP_URL_BASE,
        notes_file: Some("nip_34.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "Code Hosting (/code) implements full NIP-34 repos, patches, PRs, issues, and states alongside community extensions: kind 52 SSH keys, kind 9806 bounties, nostr.git.review labels (plus legacy 9805/9807), and NIP-82 software releases (30063/3063).",
        ),
    },
    nip_entry("36", "Sensitive Content", None, Some("nip_36.md")),
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "37",
        title: "Draft Wraps",
        kinds: Some("31234, 10013"),
        upstream_url: NIP_URL_BASE,
        notes_file: Some("nip_37.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "NIP-44 encrypted kind 31234 relay drafts synced via kind 10013 Private Outbox relays across Short Notes (NoteComposer), Direct Messages, Articles, Wiki, Publications, and Protocol Spec composers.",
        ),
    },
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "38",
        title: "User Statuses",
        kinds: Some("30315"),
        upstream_url: NIP_URL_BASE,
        notes_file: Some("nip_38.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "Supports both General user statuses (d=\"general\" with inline ProfileHeader pill, editor modal, and optional expiration) and Music listening statuses (d=\"music\").",
        ),
    },
    nip_entry("39", "External Identities", Some("0"), Some("nip_39.md")),
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "40",
        title: "Expiration Timestamp",
        kinds: None,
        upstream_url: NIP_URL_BASE,
        notes_file: Some("nip_40.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "Enforced universally across local storage (PolicyNdb) and feed rendering, with user-selectable expiration presets in NoteComposer and 24-hour Ephemeral Stories.",
        ),
    },
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "41",
        title: "Editable Short Notes",
        kinds: Some("1010"),
        upstream_url: "https://github.com/vitorpamplona/nips/blob/09da0dd779db90f41a557f199cc483be6f4916c5/41.md",
        notes_file: Some("nip_41.md"),
        naddr: None,
        event: None,
        status: SpecStatus::DraftExternal {
            note: "External draft proposal (not yet merged into nostr-protocol/nips).",
        },
        impl_notes: Some(
            "Publishes kind 1010 replacement bodies signed by the original note author with NIP-31 alt tag, optional summary, extracted mentions/custom emojis, relay hint, and author pubkey hint; hydrated in both NoteCard and ThreadedComment with merged-tag NIP-36 CW evaluation.",
        ),
    },
    nip_entry("42", "Client Auth to Relays", Some("22242"), Some("nip_42.md")),
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "43",
        title: "Relay Access Metadata and Requests",
        kinds: Some("33534, 13534, 10010, 8000, 8001, 28934, 28936"),
        upstream_url: NIP_URL_BASE,
        notes_file: Some("nip_43.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "Supports relay membership lists (13534) and role definitions (33534) verified against NIP-11 `self` pubkeys, user membership lists (10010), add/remove notifications (8000/8001), join/leave requests (28934/28936), and NIP-86 `createclaim` invite minting.",
        ),
    },
    nip_entry("44", "Encrypted Payloads", None, Some("nip_44.md")),
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "45",
        title: "Counting results",
        kinds: None,
        upstream_url: NIP_URL_BASE,
        notes_file: Some("nip_45.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "Per-relay `relay.notifications()` COUNT queries with one-shot NIP-42 AUTH retry on `CLOSED: auth-required:`, adaptive rate-limit tracking, and exact event-fetch fallback (HLL merging intentionally deferred pending SDK `RelayMessage::Count` HLL support).",
        ),
    },
    nip_entry("46", "Remote Signing", Some("24133"), Some("nip_46.md")),
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "47",
        title: "Wallet Connect",
        kinds: Some("13194, 23194, 23195, 23196, 23197"),
        upstream_url: NIP_URL_BASE,
        notes_file: Some("nip_47.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "Non-custodial remote wallet connector across all builds (including Play Store) with /wallet workspace (FOSS), BOLT12 `pay` capability detection for NIP-B1 zaps, 3-tier fail-closed error policy (`Ambiguous` retry lock), and per-account secure credential storage.",
        ),
    },
    nip_entry("48", "Proxy Tags", None, Some("nip_48.md")),
    nip_entry("49", "Private Key Encryption", None, Some("nip_49.md")),
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "50",
        title: "Search Capability",
        kinds: None,
        upstream_url: NIP_URL_BASE,
        notes_file: Some("nip_50.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "Combines NIP-50 relays (including Brainstorm WoT `observer:` dialect splitting) with deep backend-aware local search (`nostrdb` FTS / SQLite / paged scans), word-boundary `-exclude`, extended query grammar (`OR`, `to:`, `label:`, `group:`, `kind:reply`/`media`, NIP-73 scopes), inline filter chips, and NIP-78 Saved Searches.",
        ),
    },
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "51",
        title: "Lists",
        kinds: Some("10000-10030, 30000-30030, 39089"),
        upstream_url: NIP_URL_BASE,
        notes_file: Some("nip_51.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "Supports standard NIP-51 lists, Starter Packs (39089), Close Friends follow sets (30000 d=\"close-friends\"), and specialized community relay list kinds (10086 indexer, 10087 proxy, 10088 broadcast, 10089 trusted).",
        ),
    },
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "52",
        title: "Calendar Events",
        kinds: Some("31922, 31923, 31924, 31925"),
        upstream_url: NIP_URL_BASE,
        notes_file: Some("nip_52.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "nostr.blue extends NIP-52 with availability templates (31926), availability blocks (31927), structured venue/cancellation/RSVP-limit tags, and Marmot MLS encrypted group calendars — documented in NBIP-02 (/nips/nbip-02).",
        ),
    },
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "53",
        title: "Live Activities",
        kinds: Some("30311, 30312, 30313, 1311"),
        upstream_url: NIP_URL_BASE,
        notes_file: Some("nip_53.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "Supports live video streams (30311), live chat (1311), and Nests MoQ live audio rooms (30312 with status=live/planned + starts, 10112 server list, 4312 room admin events).",
        ),
    },
    nip_entry("54", "Wiki", Some("30818, 30819, 818, 10101, 10102"), Some("nip_54.md")),
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "55",
        title: "Android Signer Application",
        kinds: None,
        upstream_url: NIP_URL_BASE,
        notes_file: Some("nip_55.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "Android ContentResolver & Intent signer bridge supporting `get_public_key`, `sign_event`, `nip04_*`, `nip44_*`, and `sign_psbt` (signing NIP-BC Taproot PSBTs without importing raw nsec).",
        ),
    },
    nip_entry("56", "Reporting", Some("1984"), Some("nip_56.md")),
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "57",
        title: "Lightning Zaps",
        kinds: Some("9734, 9735"),
        upstream_url: NIP_URL_BASE,
        notes_file: Some("nip_57.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "Fail-closed receipt verification (`nip57_verify`), Hamilton largest-remainder zap splits (including LN-address and NIP-A3 targets), 1-tap Quick-Zap with customizable presets, and `NONZAP` mode (default in DMs for zero public Nostr trace).",
        ),
    },
    nip_entry("58", "Badges", Some("30009, 8, 30008"), Some("nip_58.md")),
    nip_entry("59", "Gift Wrap", Some("13, 1059"), Some("nip_59.md")),
    nip_entry("60", "Cashu Wallet", Some("17375, 7375, 7376, 7374"), Some("nip_60.md")),
    nip_entry("61", "Nutzaps", Some("10019, 9321"), Some("nip_61.md")),
    nip_entry("62", "Request to Vanish", Some("62"), Some("nip_62.md")),
    nip_entry("64", "Chess (PGN)", Some("64"), Some("nip_64.md")),
    nip_entry("65", "Relay List Metadata", Some("10002"), Some("nip_65.md")),
    nip_entry("66", "Relay Liveness Monitoring", Some("30166, 10166"), Some("nip_66.md")),
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "68",
        title: "Picture-first feeds",
        kinds: Some("20"),
        upstream_url: NIP_URL_BASE,
        notes_file: Some("nip_68.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "Powers /photos (Moments Journal + Contact Sheet Grid, Close Friends E2E, Around Me geo feed) with full multi-image imeta, `annotate-user` coordinate tags, `size`/`service`, inline carousel touch-swipe, pointer-drag crop studio, and lightbox Save/Share.",
        ),
    },
    nip_entry("69", "P2P Order events", Some("38383"), Some("nip_69.md")),
    nip_entry("70", "Protected Events", None, Some("nip_70.md")),
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "71",
        title: "Video Events",
        kinds: Some("21, 22, 34235, 34236"),
        upstream_url: NIP_URL_BASE,
        notes_file: Some("nip_71.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "Publishes modern regular kinds 21/22 by default while reading legacy 34235/34236; supports `segment` chapters with timeline markers, timed-text subtitle tracks (kind 39307), video curation sets (30005), and 24-hour expiring kind 22 stories.",
        ),
    },
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "72",
        title: "Moderated Communities",
        kinds: Some("34550, 4550"),
        upstream_url: NIP_URL_BASE,
        notes_file: Some("nip_72.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Unrecommended {
            replacement_route: Some("nip-29"),
            note: "Legacy moderated communities; superseded by NIP-29 Relay-based Groups.",
        },
        impl_notes: None,
    },
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "73",
        title: "External Content IDs",
        kinds: Some("i, k tags"),
        upstream_url: NIP_URL_BASE,
        notes_file: Some("nip_73.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "Powers /topics, Podcasting 2.0 GUIDs & Favorites (10333), Pinboard external pins (NBIP-01), Place/GeoJSON identifiers (37515 + normalized kind 31555 / legacy 38381 reviews), NIP-BC transaction tags (`bitcoin:tx:<txid>`), and Search scopes (`site:`, `isbn:`, `doi:`, `geo:`, `isan:`, `podcast:guid:`).",
        ),
    },
    nip_entry("75", "Zap Goals", Some("9041"), Some("nip_75.md")),
    nip_entry("77", "Negentropy Syncing", None, Some("nip_77.md")),
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "78",
        title: "App-specific data",
        kinds: Some("30078"),
        upstream_url: NIP_URL_BASE,
        notes_file: Some("nip_78.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "nostr.blue consolidates encrypted cross-device settings into versioned NIP-44 kind 30078 envelopes (d=\"nostr.blue/prefs\", \"nostr.blue/p2p\") with lean-build carry-forward preservation — documented in NBIP-03 (/nips/nbip-03) and NBIP-04 (/nips/nbip-04).",
        ),
    },
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "7D",
        title: "Forum Threads",
        kinds: Some("11, 1111"),
        upstream_url: NIP_URL_BASE,
        notes_file: Some("nip_7D.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "Full bidirectional interoperability in /topics: reads and publishes kind 11 threaded topic posts alongside NIP-22 kind 1111 replies, chronological >>short_id quote chains, bump ordering, and optional ephemeral NIP-13 Proof-of-Work identities.",
        ),
    },
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "82",
        title: "Software Application & Release Artifacts",
        kinds: Some("32267, 30063, 3063"),
        upstream_url: NIP_URL_BASE,
        notes_file: Some("nip_82.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "Implemented in Code Hosting (/code) for publishing and browsing Release Artifact Sets (kind 30063) and Software Assets (kind 3063) linked to NIP-34 repositories.",
        ),
    },
    nip_entry("84", "Highlights", Some("9802"), Some("nip_84.md")),
    nip_entry("85", "Trusted Assertions", Some("10040, 30382, 30383, 30384, 30385"), Some("nip_85.md")),
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "86",
        title: "Relay Management API",
        kinds: None,
        upstream_url: NIP_URL_BASE,
        notes_file: Some("nip_86.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "Implemented via crates/protocol/src/nips/nip86.rs with NIP-98 payload-hash auth, strict `application/nostr+json+rpc` headers, all 32 standard methods (including NIP-43 role and invite-claim RPCs), dynamic `supportedmethods` gating, and the tabbed Admin Console in /relays/:relay_id.",
        ),
    },
    nip_entry("87", "Mint Discoverability", Some("38000, 38172, 38173"), Some("nip_87.md")),
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "88",
        title: "Polls",
        kinds: Some("1068, 1018"),
        upstream_url: NIP_URL_BASE,
        notes_file: Some("nip_88.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "Supports standard NIP-88 polls (1068/1018) as well as reading legacy experimental Zap Polls (kind 6969).",
        ),
    },
    nip_entry("89", "App Handlers", Some("31989, 31990"), Some("nip_89.md")),
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "90",
        title: "Data Vending Machines",
        kinds: Some("5000-5999, 6000-6999, 7000"),
        upstream_url: NIP_URL_BASE,
        notes_file: Some("nip_90.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Unrecommended {
            replacement_route: None,
            note: "Marked unrecommended upstream; supported in nostr.blue for interoperable DVM feeds and discovery jobs.",
        },
        impl_notes: Some(
            "Powers the interactive /dvm job runner and first-class `FeedSource::Dvm` (`kind 5300`) feeds pinnable directly inside the Home feed switcher.",
        ),
    },
    nip_entry("92", "Media Attachments", Some("imeta tag"), Some("nip_92.md")),
    nip_entry("94", "File Metadata", Some("1063"), Some("nip_94.md")),
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "96",
        title: "HTTP File Storage",
        kinds: None,
        upstream_url: NIP_URL_BASE,
        notes_file: Some("nip_96.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Unrecommended {
            replacement_route: Some("bud-01"),
            note: "Legacy HTTP file storage; superseded by Blossom (BUD-01 / NIP-B7).",
        },
        impl_notes: Some(
            "Web-only `nostr.build` GIF upload option (`nip96_store`) with NIP-98 auth and response SHA-256 verification; Desktop and Android return an unsupported stub, and `/.well-known/nostr/nip96.json` discovery and async `processing_url` polling are not implemented. General cross-platform media uploads use Blossom (BUD-01 / NIP-B7).",
        ),
    },
    nip_entry("98", "HTTP Auth", Some("27235"), Some("nip_98.md")),
    nip_entry("99", "Classified Listings", Some("30402, 30403"), Some("nip_99.md")),
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "101e",
        title: "Fitness Workouts",
        kinds: Some("1301, 33401"),
        upstream_url: "",
        notes_file: Some("nip_101e.md"),
        naddr: None,
        event: None,
        status: SpecStatus::DraftExternal {
            note: "External community draft for Nostr fitness workouts (not merged into nostr-protocol/nips).",
        },
        impl_notes: Some(
            "Supports kind 1301 workout records in both observed wire forms (verb-tag activity form and template-coordinate strength form) plus kind 33401 exercise templates.",
        ),
    },
    nip_entry("A0", "Voice Messages", Some("1222, 1244"), Some("nip_A0.md")),
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "A3",
        title: "Payment Targets (payto)",
        kinds: Some("10133"),
        upstream_url: NIP_URL_BASE,
        notes_file: Some("nip_A3.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "Canonicalizes common ticker aliases (btc, ln, eth, xmr, cashapp, etc.) on parse/publish, preserves unknown types via RFC-8905 payto:// URIs, surfaces profile pills and Zap Modal method chips, and respects Play Store external-payment-URI isolation (QR/copy only on Play builds).",
        ),
    },
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "AC",
        title: "WebRTC Audio & Video Calls",
        kinds: Some("21059, 25050-25055"),
        upstream_url: "",
        notes_file: Some("nip_AC.md"),
        naddr: None,
        event: None,
        status: SpecStatus::DraftExternal {
            note: "External draft proposal for ephemeral gift-wrapped WebRTC call signaling (not yet merged into nostr-protocol/nips).",
        },
        impl_notes: Some(
            "1:1 and mesh group voice/video calls over direct ephemeral kind 21059 wraps and signed kinds 25050-25055 with 20s freshness cutoff, two-layer ICE buffering, deterministic mesh/glare tie-breakers, TURN-only relay privacy mode, lazy public/webrtc-call.js engine, Android CallForegroundService + PiP, and Linux WebKitGTK permission mediation.",
        ),
    },
    nip_entry("B0", "Web Bookmarks", Some("39701"), Some("nip_B0.md")),
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "B1",
        title: "BOLT12 Offers & Zaps",
        kinds: Some("10058, 9737, 9736"),
        upstream_url: "",
        notes_file: Some("nip_B1.md"),
        naddr: None,
        event: None,
        status: SpecStatus::DraftExternal {
            note: "External draft proposal for BOLT12 offers and self-verifying payer-proof zaps (not yet merged into nostr-protocol/nips).",
        },
        impl_notes: Some(
            "Pure-Rust kind 10058 offer lists, kind 9737 zap intents, and fail-closed kind 9736 `lnp1` payer-proof Merkle/BIP-340 verification (`lightning/bolts#1346`) deduplicated by payment hash. Supports NWC BOLT12 zaps on all builds (including Play Store), Cashu NUT-25 plain BOLT12 NonZap payments (FOSS), and feed/notification aggregation.",
        ),
    },
    nip_entry("B7", "Blossom", Some("10063, 24242"), Some("nip_B7.md")),
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "BC",
        title: "Bitcoin On-Chain Zaps",
        kinds: Some("8333"),
        upstream_url: "",
        notes_file: Some("nip_BC.md"),
        naddr: None,
        event: None,
        status: SpecStatus::DraftExternal {
            note: "External draft proposal for Bitcoin L1 on-chain zaps and deterministic Nostr-key Taproot addresses (not yet merged into nostr-protocol/nips).",
        },
        impl_notes: Some(
            "Offline kind 8333 codec, BIP-341 Nostr-key Taproot (`bc1p`) derivation, BIP-352 Silent Payment decoding, and SPV Merkle verification compile in all builds. FOSS builds add the dual BTC L1 wallet (default BIP-84 Native SegWit Funding Key + switchable NIP-BC Taproot + 1-click sweep + Android NIP-55 `sign_psbt`) and opt-in Esplora kind 8333 verification.",
        ),
    },
    nip_entry("C0", "Code Snippets", Some("1337"), Some("nip_C0.md")),
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "EE",
        title: "E2EE MLS Protocol",
        kinds: Some("30443, 443, 444, 445, 10051"),
        upstream_url: NIP_URL_BASE,
        notes_file: Some("nip_EE.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Unrecommended {
            replacement_route: None,
            note: "Marked unrecommended upstream (superseded by the Marmot Protocol at github.com/marmot-protocol/marmot).",
        },
        impl_notes: Some(
            "Implemented via crates/marmot (native) and the lazy /marmot-worker.js sidecar (Web) with Post-Quantum MLS (`0x0020` ML-KEM-768 + ML-DSA-44), `0xF2E1` Blossom external ratchet trees, encrypted group calendars (NBIP-02), and MIP-05 `marmot-push-v2` push notifications (/nips/community-mip-05).",
        ),
    },
    nip_entry("5A", "Static Websites (nsites)", Some("15128, 35128"), Some("nip_5A.md")),
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "F4",
        title: "Podcasts",
        kinds: Some("54, 10154, 10164, 10054"),
        upstream_url: NIP_URL_BASE,
        notes_file: Some("nip_F4.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "Reads both official NIP-F4 regular episodes (kind 54) and legacy addressable episodes (kinds 30054 + 30078). Podcast subscriptions use NIP-51 kind 30003 (d=\"podcast-subscriptions\").",
        ),
    },
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "OA",
        title: "Owner-to-Agent Delegation",
        kinds: Some("22242, 31871"),
        upstream_url: "",
        notes_file: Some("nip_OA.md"),
        naddr: None,
        event: None,
        status: SpecStatus::DraftExternal {
            note: "External community draft for Nostr owner-to-agent delegation & NIP-42 AUTH proof tags (not merged into nostr-protocol/nips).",
        },
        impl_notes: Some(
            "Supports creating, inspecting, and revoking Owner-to-Agent delegations in /attestations and automatically injecting delegation_owner / delegation_proof tags into NIP-42 kind 22242 relay AUTH events.",
        ),
    },
    // --- NBIPs (Nostr Blue Improvement Possibilities) ---
    SupportedSpec {
        spec_type: SpecType::Nbip,
        number: "01",
        title: "Pinboards",
        kinds: Some("30067, 39067"),
        upstream_url: NBIP_URL_BASE,
        notes_file: Some("nbip_01.md"),
        naddr: None,
        event: Some(PINBOARDS_LIVE_NADDR),
        status: SpecStatus::Active,
        impl_notes: Some(
            "Dual-hosted (v1.1): bundled here and published natively as a kind 30817 event (d=\"pinboards\"). Powers /pinboards visual curation (collaborative boards, nested boards, playable mixtape boards, wishlists, Pin Inbox, quiet moodboards), /recipes Cookbooks, and /places Trip Boards.",
        ),
    },
    SupportedSpec {
        spec_type: SpecType::Nbip,
        number: "02",
        title: "Calendar Extensions (Availability, Booking & Encrypted Group Calendars)",
        kinds: Some("31926, 31927, 31922-31925"),
        upstream_url: NBIP_URL_BASE,
        notes_file: Some("nbip_02.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "Backward-compatible extensions over NIP-52 powering /calendar availability scheduling, NIP-17 booking DMs, venue/RSVP-limit/cancellation metadata, and Marmot MLS private group calendars.",
        ),
    },
    SupportedSpec {
        spec_type: SpecType::Nbip,
        number: "03",
        title: "Unified Encrypted Client Preferences (NIP-78 Schema)",
        kinds: Some("30078"),
        upstream_url: NBIP_URL_BASE,
        notes_file: Some("nbip_03.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "Versioned NIP-44 self-encrypted envelopes (d=\"nostr.blue/prefs\", \"nostr.blue/p2p\", \"nostr.blue/p2p/trades-archive\") with lean-build carry-forward preservation and secret sanitization for local caches.",
        ),
    },
    SupportedSpec {
        spec_type: SpecType::Nbip,
        number: "04",
        title: "Stealth Private Lists, Companion Blobs & Private Outbox",
        kinds: Some("10013, 30078, 30029, 10026"),
        upstream_url: NBIP_URL_BASE,
        notes_file: Some("nbip_04.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "Powers stealth NIP-44 private lists under opaque kind 30078 d-tags, kind 10013 Private Outbox routing, encrypted Trip Scratchpad / Travel Passport / My Kitchen companion blobs, and subscribable mute sets (30029 / 10026).",
        ),
    },
    SupportedSpec {
        spec_type: SpecType::Nbip,
        number: "05",
        title: "Bitcoin Cash On-Chain Tips & CashAddr Discovery",
        kinds: Some("9323, 10133, 30078, 9735"),
        upstream_url: NBIP_URL_BASE,
        notes_file: Some("nbip_05.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "Powers /wallet (Bitcoin Cash) self-custodial BIP-44 tips, CashAddr discovery (NIP-A3 kind 10133 + optional legacy kind 30078/kind 0), NBT1 OP_RETURN context binding, Fulcrum raw-tx/DSProof/SPV verification, and legacy kind 9735 #bch-tip interop.",
        ),
    },
    // --- External Community Specs ---
    SupportedSpec {
        spec_type: SpecType::Community,
        number: "nips-on-nostr",
        title: "NIPs on Nostr",
        kinds: Some("30817"),
        upstream_url: "",
        notes_file: Some("community_nips_on_nostr.md"),
        naddr: Some(
            "naddr1qvzqqqrcvypzqprpljlvcnpnw3pejvkkhrc3y6wvmd7vjuad0fg2ud3dky66gaxaqqxku6tswvkk7m3ddehhxarjqk4nmy",
        ),
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "Meta-specification for community-authored kind 30817 NIPs (including structured k-tag kind names and fork tags). Fetched live from relays with local offline fallback.",
        ),
    },
    SupportedSpec {
        spec_type: SpecType::Community,
        number: "attestations",
        title: "Attestations & Trusted Lists",
        kinds: Some("31871, 31872, 31873, 31874, 11871, 30392-30395"),
        upstream_url: "https://attestr.xyz/developers",
        notes_file: Some("community_attestations.md"),
        naddr: Some(
            "naddr1qvzqqqrcvypzp384u7n44r8rdq74988lqcmggww998jjg0rtzfd6dpufrxy9djk8qyfhwumn8ghj7un9d3shjtnyv9ujuct89uqqcct5w3jhxarpw35k7mnnaawl4h",
        ),
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "Supports kind 31871-31874 attestations/requests/recommendations, kind 11871 proficiency declarations, and distributed trusted lists (30392-30395), with awareness of NIP-03 kind 1040 OpenTimestamps anchors.",
        ),
    },
    SupportedSpec {
        spec_type: SpecType::Community,
        number: "music-tracks",
        title: "Music Tracks",
        kinds: Some("36787"),
        upstream_url: "",
        notes_file: Some("community_music_tracks.md"),
        naddr: Some(
            "naddr1qqxx6atnd93j6arjv93kkuczyqduwzspfzelx9k6x0lrez0j8cl8rtz0lxvqylk8z2ustnfy76jpzqcyqqq8scgyxv0z4",
        ),
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "Powers Nostr-native music tracks in /music alongside RSS/Wavlake sources. Fetched live from relays with local offline fallback.",
        ),
    },
    SupportedSpec {
        spec_type: SpecType::Community,
        number: "music-playlists",
        title: "Music Playlists",
        kinds: Some("34139"),
        upstream_url: "",
        notes_file: Some("community_music_playlists.md"),
        naddr: Some(
            "naddr1qqsx6atnd93j6urvv9ukc6tnw3ej6amfw35z6urr95erqtt8w45kguczyrmey2s2mvl6fhd9am92vtm00mnpt8ml2hsgqdngd35wpquzcdrcsqcyqqq8scg50w9jj",
        ),
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "Supports kind 34139 playlists with kind 36787 track coordinates and Podcasting 2.0 GUIDs, plus read fallback for playlist-shaped NIP-51 kind 30003 bookmark sets.",
        ),
    },
    SupportedSpec {
        spec_type: SpecType::Community,
        number: "stories",
        title: "Ephemeral Stories & Close Friends",
        kinds: Some("20, 22, 1417, 30000"),
        upstream_url: "",
        notes_file: Some("community_stories_close_friends.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "24-hour expiring kind 20/22 stories with text stickers, dual-namespace NIP-32 #L labels, opt-in NIP-59 kind 1417 view receipts (off by default, routed strictly to NIP-17 inbox relays), and AES-256-GCM encrypted Close Friends stories (30000 d=\"close-friends\").",
        ),
    },
    SupportedSpec {
        spec_type: SpecType::Community,
        number: "radio",
        title: "Internet Radio",
        kinds: Some("31237, 31238, 31239, 31240"),
        upstream_url: "https://github.com/zeSchlausKwab/wavefunc/blob/main/SPEC.md",
        notes_file: Some("community_radio.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "Powers /radio using kind 31237 station metadata plus observer telemetry kinds 31238 (Station Health), 31239 (Now Playing), and 31240 (Signal Charts) over wss://relay.wavefunc.live.",
        ),
    },
    SupportedSpec {
        spec_type: SpecType::Community,
        number: "recipes",
        title: "Recipes",
        kinds: Some("30023"),
        upstream_url: "https://github.com/zapcooking/frontend",
        notes_file: Some("community_recipes.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "Structured NIP-23 kind 30023 culinary recipes using #nostrcooking / #zapcooking tag prefixes, lenient/lossless section parsing, scaling & unit conversion, Cook Mode, PlatedBy, NIP-A0 Voice Kitchen Tips, Kitchen Soundtracks, Dinner Party potlucks (NBIP-02), and My Kitchen companion blobs (NBIP-04).",
        ),
    },
    SupportedSpec {
        spec_type: SpecType::Community,
        number: "entity-ratings",
        title: "Structured Entity Star Ratings",
        kinds: Some("34259"),
        upstream_url: "",
        notes_file: Some("community_entity_ratings.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "Addressable 1-5 star ratings scoped by mark namespace (recipes, places, products, books, general) with deterministic d-tags and Web-of-Trust filtering.",
        ),
    },
    SupportedSpec {
        spec_type: SpecType::Community,
        number: "places",
        title: "GeoJSON Places & Reviews",
        kinds: Some("37515, 38381, 31555"),
        upstream_url: "",
        notes_file: Some("community_places.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "Powers /places with kind 37515 GeoJSON places, OSM/BTCMap linkage, sovereign business storefront self-claiming, future-time opening_hours evaluation, kind 38381/31555 reviews, #checkin / #spent-sats check-ins, Trip Planning Pinboards (NBIP-01), and encrypted Travel Passports (NBIP-04).",
        ),
    },
    SupportedSpec {
        spec_type: SpecType::Community,
        number: "scruple-tips",
        title: "Scruple Tips",
        kinds: Some("10022, 9322"),
        upstream_url: "https://github.com/nostr-protocol/nips/pull/2579",
        notes_file: Some("community_scruple_tips.md"),
        naddr: None,
        event: None,
        status: SpecStatus::DraftExternal {
            note: "Community NIP PR #2579 (SIP-0002 post-quantum Scruple eCash tips); local archive bundled in nostr.blue.",
        },
        impl_notes: Some(
            "Powers opt-in /wallet (Scruple) post-quantum XSL tipping with replaceable kind:10022 tip configuration (SQIsign pubkey + accepted SIP-0002 federations), NIP-A3 kind:10133 L1 receiving, kind:9322 context-bound P2PK tips, offline scashA token validation & cm-deduplicated tallies, and automatic recipient swap-on-receipt.",
        ),
    },
    SupportedSpec {
        spec_type: SpecType::Community,
        number: "clink",
        title: "CLINK (Common Lightning Interface for Nostr Keys)",
        kinds: Some("21001, 21002, 21003"),
        upstream_url: "",
        notes_file: Some("community_clink.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "Pure-Rust Bech32 TLV pointer codecs (`noffer1`, `ndebit1`, `nmanage1`) and NIP-44 ephemeral RPC wire DTOs compile in all builds; FOSS builds add throwaway-key Offer invoice resolution (21001), persistent-signer Debit payments and recurring budgets (21002), profile/NIP-05 discovery, and /wallet CLINK workspace.",
        ),
    },
    SupportedSpec {
        spec_type: SpecType::Community,
        number: "encrypted-push",
        title: "Encrypted Push Notifications",
        kinds: Some("3079, 3080, 3083"),
        upstream_url: "",
        notes_file: Some("community_encrypted_push.md"),
        naddr: None,
        event: None,
        status: SpecStatus::DraftExternal {
            note: "Community encrypted push registration & HTTP push relay wake specification (not yet merged into nostr-protocol/nips).",
        },
        impl_notes: Some(
            "NIP-44 encrypted push control events (`3079`/`3080`/`3083`, <7-day expiration) and HTTP Push Relay (`22242` registration -> `p`-tag-stripped `1059` wakes) with Android flavor isolation (UnifiedPush on FOSS APK, silent-wake FCM on Play Store AAB), shade RemoteInput quick-reply, and Privacy Lock redaction.",
        ),
    },
    SupportedSpec {
        spec_type: SpecType::Community,
        number: "mip-05",
        title: "Marmot Push Notifications (MIP-05)",
        kinds: Some("446, 447, 448, 449"),
        upstream_url: "https://github.com/marmot-protocol/marmot",
        notes_file: Some("community_mip_05.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "Post-quantum `marmot-push-v2` inside crates/marmot and the lazy /marmot-worker.js sidecar: per-leaf `0xF2E3` capability, XWingDraft06 HPKE `2,170 B` encrypted token chunks, MLS leaf `SignWithLabel(\"MarmotPushRecordV2\", ...)` signatures, `8 + 1` CSPRNG-padded anonymous kind 446 triggers, anti-downgrade policy in PQ groups, and `pending_confirmation` suppression.",
        ),
    },
    // --- NUTs (Cashu) ---
    nut_entry("00", "Notation and Encoding", Some("nut_00.md"), None),
    nut_entry("01", "Mint public keys", Some("nut_01.md"), None),
    nut_entry("02", "Keysets and fees", Some("nut_02.md"), None),
    nut_entry("03", "Swapping tokens", Some("nut_03.md"), None),
    nut_entry("04", "Minting tokens", Some("nut_04.md"), None),
    nut_entry("05", "Melting tokens", Some("nut_05.md"), None),
    nut_entry("06", "Mint info", Some("nut_06.md"), None),
    nut_entry("07", "Token state check", Some("nut_07.md"), None),
    nut_entry("08", "Overpaid fees", Some("nut_08.md"), None),
    nut_entry("09", "Signature restore", Some("nut_09.md"), None),
    nut_entry("10", "Spending conditions", Some("nut_10.md"), None),
    nut_entry(
        "11",
        "P2PK",
        Some("nut_11.md"),
        Some(
            "Upstream Cashu v3 folded P2PK into NUT-10 and archived 11.md under legacy/11.md; nostr.blue (cdk 0.18) supports P2PK locks for NIP-61 Nutzaps and P2PK sends.",
        ),
    ),
    nut_entry(
        "12",
        "DLEQ proofs",
        Some("nut_12.md"),
        Some(
            "Upstream Cashu v3 folded DLEQ verification into NUT-00 and archived 12.md under legacy/12.md; nostr.blue (cdk 0.18) verifies DLEQ proofs on mint signatures.",
        ),
    ),
    nut_entry("13", "Deterministic secrets", Some("nut_13.md"), None),
    nut_entry(
        "14",
        "HTLCs",
        Some("nut_14.md"),
        Some(
            "Upstream Cashu v3 folded HTLC spending conditions into NUT-10 and archived 14.md under legacy/14.md; supported via cdk 0.18.",
        ),
    ),
    nut_entry("15", "Multi-path payments", Some("nut_15.md"), None),
    nut_entry(
        "16",
        "Animated QR codes",
        Some("nut_16.md"),
        Some(
            "Tokens render as static QR or animated ur:bytes fountain frames via cdk TokenUrEncoder/Decoder, with live camera reassembly in the Receive modal.",
        ),
    ),
    nut_entry("17", "WebSocket subscriptions", Some("nut_17.md"), None),
    nut_entry("18", "Payment requests", Some("nut_18.md"), None),
    nut_entry("19", "Cached responses", Some("nut_19.md"), None),
    nut_entry(
        "20",
        "Signature on mint quote",
        Some("nut_20.md"),
        Some(
            "Powered by cdk 0.18.9: mint NUT-20 support is detected and surfaced in mint details, with deterministic quote-locking public keys and signed mint quote redemption.",
        ),
    ),
    nut_entry("21", "Clear authentication", Some("nut_21.md"), None),
    nut_entry("22", "Blind authentication", Some("nut_22.md"), None),
    nut_entry("23", "Payment Method: BOLT11", Some("nut_23.md"), None),
    nut_entry(
        "24",
        "HTTP 402 Payment Required",
        Some("nut_24.md"),
        Some(
            "Handles HTTP 402 X-Cashu / X-Lightning challenges in BUD-07 paid Blossom flows via the Cashu wallet or WebLN with automatic proof retry.",
        ),
    ),
    nut_entry(
        "25",
        "Payment Method: BOLT12",
        Some("nut_25.md"),
        Some(
            "Capability-gated on each mint's nut04/nut05 method lists; supports lno1 BOLT12 offers, BIP-321 bitcoin:?lno=/lightning= URIs (including amountless offers with sub-sat msat guard), and plain BOLT12 NonZap payments in ZapModal (FOSS).",
        ),
    ),
    nut_entry("26", "Payment Request Bech32m Encoding", Some("nut_26.md"), None),
    nut_entry(
        "27",
        "Nostr Mint Backup",
        Some("nut_27.md"),
        Some(
            "Stores encrypted kind 30078 mint-list backups under seed-derived keys for cross-device Cashu wallet restore.",
        ),
    ),
    nut_entry("28", "Pay-to-Blinded-Key (P2BK)", Some("nut_28.md"), None),
    nut_entry("29", "Batched Minting", Some("nut_29.md"), None),
    nut_entry(
        "30",
        "Payment Method: Onchain",
        Some("nut_30.md"),
        Some(
            "Capability-gated on each mint's nut04/nut05 method lists; supports on-chain deposits and fee-selectable async melt withdrawals when a mint exposes a BDK backend.",
        ),
    ),
    // --- BUDs (Blossom) ---
    bud_entry("01", "Server requirements", None, Some("bud_01.md")),
    bud_entry("02", "Blob upload", Some("24242"), Some("bud_02.md")),
    bud_entry("03", "User Server List", Some("10063"), Some("bud_03.md")),
    bud_entry("04", "Mirroring blobs", Some("24242"), Some("bud_04.md")),
    bud_entry("05", "Media optimization", None, Some("bud_05.md")),
    bud_entry("06", "Upload requirements", None, Some("bud_06.md")),
    bud_entry("07", "Paid upload and download", None, Some("bud_07.md")),
    bud_entry("08", "Nostr File Metadata Tags", Some("imeta tag"), Some("bud_08.md")),
    bud_entry("09", "Blob Report", Some("1984"), Some("bud_09.md")),
    bud_entry("10", "Blossom URI Schema", None, Some("bud_10.md")),
    SupportedSpec {
        spec_type: SpecType::Bud,
        number: "11",
        title: "Nostr Authorization",
        kinds: Some("24242"),
        upstream_url: BUD_URL_BASE,
        notes_file: Some("bud_11.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "Host-scoped kind 24242 authorization for upload, delete, and mirror flows plus reactive host-consented `401 Unauthorized` `t=get` read-auth fallback for gated media blobs.",
        ),
    },
    bud_entry("12", "Blob management", Some("24242"), Some("bud_12.md")),
    bud_entry("13", "Path-based blob upload", Some("24242"), Some("bud_13.md")),
    // --- NIP-5D Community Spec (Interactive Napplets) ---
    SupportedSpec {
        spec_type: SpecType::Community,
        number: "5D",
        title: "Interactive Nostr Applets (napplets)",
        kinds: Some("15129, 35129, 5129"),
        upstream_url: "https://github.com/nostr-protocol/nips/blob/master/5A.md",
        notes_file: Some("nip_5D.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "Powers /sites and /sites/open/:address with sandboxed execution (WRY custom protocol on Desktop/Android, Service Worker on Web), partitioned SHA-256 verified offline caching, 3-stage brokered window.napplet / window.nostr consent, and Fast Pass / Sidebar pinning.",
        ),
    },
    // --- NKBIPs (Nostr Knowledge Base Implementation Possibilities) ---
    SupportedSpec {
        spec_type: SpecType::Nkbip,
        number: "01",
        title: "Curated Publications",
        kinds: Some("30040, 30041"),
        upstream_url: "https://nostrhub.io/naddr1qvzqqqrcvypzplfq3m5v3u5r0q9f255fdeyz8nyac6lagssx8zy4wugxjs8ajf7pqydhwumn8ghj7argv43kjarpv3jkctnwdaehgu339e3k7mgprfmhxue69uhhg6r9vehhyetnwshxummnw3erztnrdaksqzrwdd3xjupdxqcs64z8m4",
        notes_file: Some("nkbip_01.md"),
        naddr: None,
        event: Some(
            "naddr1qvzqqqrcvypzplfq3m5v3u5r0q9f255fdeyz8nyac6lagssx8zy4wugxjs8ajf7pqydhwumn8ghj7argv43kjarpv3jkctnwdaehgu339e3k7mgprfmhxue69uhhg6r9vehhyetnwshxummnw3erztnrdaksqzrwdd3xjupdxqcs64z8m4",
        ),
        status: SpecStatus::Active,
        impl_notes: Some(
            "Powers /publications with nested 30040 indexes, standalone 30041 section viewing, 4th-element version pinning, chapter-by-chapter & continuous reading flows, and Djot/AsciiDoc/Markdown rendering. Historical 2024 origin draft: github.com/limina1/NKBIPs.",
        ),
    },
    SupportedSpec {
        spec_type: SpecType::Nkbip,
        number: "02",
        title: "Vector Embeddings",
        kinds: Some("1987"),
        upstream_url: "https://wikistr.imwald.eu/nkbip-02",
        notes_file: Some("nkbip_02.md"),
        naddr: None,
        event: Some(
            "naddr1qvzqqqrcvgpzplfq3m5v3u5r0q9f255fdeyz8nyac6lagssx8zy4wugxjs8ajf7pqydhwumn8ghj7argv43kjarpv3jkctnwdaehgu339e3k7mgprfmhxue69uhhg6r9vehhyetnwshxummnw3erztnrdaksqzrwdd3xjupdxqeq59xef0",
        ),
        status: SpecStatus::Active,
        impl_notes: Some(
            "Parses kind 1987 embedding vectors and powers cosine-similarity \"Related via Embeddings\" discovery on publications and knowledge base views.",
        ),
    },
    SupportedSpec {
        spec_type: SpecType::Nkbip,
        number: "03",
        title: "Citations",
        kinds: Some("30, 31, 32, 33"),
        upstream_url: "https://nostrhub.io/naddr1qvzqqqrcvypzplfq3m5v3u5r0q9f255fdeyz8nyac6lagssx8zy4wugxjs8ajf7pqydhwumn8ghj7argv43kjarpv3jkctnwdaehgu339e3k7mgprfmhxue69uhhg6r9vehhyetnwshxummnw3erztnrdaksqzrwdd3xjupdxqes4gdasn",
        notes_file: Some("nkbip_03.md"),
        naddr: None,
        event: Some(
            "naddr1qvzqqqrcvypzplfq3m5v3u5r0q9f255fdeyz8nyac6lagssx8zy4wugxjs8ajf7pqydhwumn8ghj7argv43kjarpv3jkctnwdaehgu339e3k7mgprfmhxue69uhhg6r9vehhyetnwshxummnw3erztnrdaksqzrwdd3xjupdxqes4gdasn",
        ),
        status: SpecStatus::Active,
        impl_notes: Some(
            "Powers /citations and inline [[citation::...]] footnote/endnote/quote/AI-prompt rendering across Wiki and Publications for kinds 30 (internal), 31 (web), 32 (hardcopy), and 33 (AI prompt).",
        ),
    },
    SupportedSpec {
        spec_type: SpecType::Nkbip,
        number: "04",
        title: "Directories (Public/Private)",
        kinds: Some("30045"),
        upstream_url: "https://nostrhub.io/naddr1qvzqqqrcvypzplfq3m5v3u5r0q9f255fdeyz8nyac6lagssx8zy4wugxjs8ajf7pqydhwumn8ghj7argv43kjarpv3jkctnwdaehgu339e3k7mgprfmhxue69uhhg6r9vehhyetnwshxummnw3erztnrdaksqzrwdd3xjupdxq6q385zc2",
        notes_file: Some("nkbip_04.md"),
        naddr: None,
        event: Some(
            "naddr1qvzqqqrcvypzplfq3m5v3u5r0q9f255fdeyz8nyac6lagssx8zy4wugxjs8ajf7pqydhwumn8ghj7argv43kjarpv3jkctnwdaehgu339e3k7mgprfmhxue69uhhg6r9vehhyetnwshxummnw3erztnrdaksqzrwdd3xjupdxq6q385zc2",
        ),
        status: SpecStatus::Active,
        impl_notes: Some(
            "Implements UNIX-style nested kind 30045 directories with NIP-44 encrypted private members, powering the Publications Bookshelf (root / my-book-collection) and direct /<naddr> directory browsing.",
        ),
    },
    SupportedSpec {
        spec_type: SpecType::Nkbip,
        number: "06",
        title: "Nostr MIME Types",
        kinds: Some("m, M tags"),
        upstream_url: "https://wikistr.imwald.eu/nkbip-06",
        notes_file: Some("nkbip_06.md"),
        naddr: None,
        event: Some(
            "naddr1qvzqqqrcvgpzplfq3m5v3u5r0q9f255fdeyz8nyac6lagssx8zy4wugxjs8ajf7pqydhwumn8ghj7argv43kjarpv3jkctnwdaehgu339e3k7mgprfmhxue69uhhg6r9vehhyetnwshxummnw3erztnrdaksqzrwdd3xjupdxqmq2kcylr",
        ),
        status: SpecStatus::Active,
        impl_notes: Some(
            "Generates and reads standard m (e.g. text/djot, text/asciidoc, text/markdown) and M category/use-case/replaceability tags to auto-select the right markup renderer.",
        ),
    },
    SupportedSpec {
        spec_type: SpecType::Nkbip,
        number: "08",
        title: "Book Wikilinks",
        kinds: Some("book:: macro"),
        upstream_url: "https://wikistr.imwald.eu/nkbip-08",
        notes_file: Some("nkbip_08.md"),
        naddr: None,
        event: Some(
            "naddr1qvzqqqrcvgpzplfq3m5v3u5r0q9f255fdeyz8nyac6lagssx8zy4wugxjs8ajf7pqyg8wumn8ghj7mn0wd68ytnhd9hx2qqgde4ky6ts95crsqvteze",
        ),
        status: SpecStatus::Active,
        impl_notes: Some(
            "Parses and renders [[book::...]] and bare book:: macros (including section ranges, named chapters, multi-refs, and version overrides) into in-app publication lookup links.",
        ),
    },
    // --- DIPs (Damus Improvement Proposals) ---
    dip_entry("03", "Private Zaps", Some("9734, 9735"), Some("dip_03.md")),
    // --- Market Spec (Open Markets / NIP-99) ---
    SupportedSpec {
        spec_type: SpecType::Market,
        number: "",
        title: "Open Markets (NIP-99 Marketplace Specification)",
        kinds: Some("30402, 30405, 30406, 30409, 3841, 30410, 31555, 16, 17"),
        upstream_url: MARKET_SPEC_FILE_URL,
        notes_file: Some("market_spec.md"),
        naddr: None,
        event: None,
        status: SpecStatus::Active,
        impl_notes: Some(
            "Powers /marketplace with NIP-99 listings (30402), collections (30405), shipping zones (30406), multi-asset BTC/Scruple NIP-17 commerce order & receipt rumors (16/17), reviews (31555), and Event Markets (30409 Market Roster, 3841 Merchant Authorization, 30410 Occurrence Product Assignment).",
        ),
    },
];

/// All supported specs.
pub fn all() -> &'static [SupportedSpec] {
    SUPPORTED_SPECS
}

/// Check whether a spec's `kinds` descriptor string contains numeric event `kind`
/// (matching exact entries like `"1040"` or inclusive ranges like `"5000-5999"`).
fn kinds_field_matches(kinds_str: &str, target: u16) -> bool {
    for token in kinds_str.split(',') {
        let tok = token.trim();
        if tok.parse::<u16>() == Ok(target) {
            return true;
        } else if let Some((lo_str, hi_str)) = tok.split_once('-')
            && let (Ok(lo), Ok(hi)) = (lo_str.trim().parse::<u16>(), hi_str.trim().parse::<u16>())
            && target >= lo
            && target <= hi
        {
            return true;
        }
    }
    false
}

/// Find the defining registered specification for a numeric Nostr event `kind`.
/// Prefers active official NIPs over legacy/community entries when multiple specs
/// reference the same kind.
pub fn find_spec_for_kind(kind: u16) -> Option<&'static SupportedSpec> {
    let mut fallback: Option<&'static SupportedSpec> = None;
    for spec in SUPPORTED_SPECS {
        let Some(kinds_str) = spec.kinds else {
            continue;
        };
        if !kinds_field_matches(kinds_str, kind) {
            continue;
        }
        if spec.spec_type == SpecType::Nip && !spec.is_legacy() {
            return Some(spec);
        }
        if fallback.is_none() {
            fallback = Some(spec);
        }
    }
    fallback
}

/// Resolve a route ID (e.g. `"nip-01"`, `"nbip-01"`, `"community-radio"`,
/// `"nut-00"`, `"market-spec"`, or a listed `naddr1…`) to a spec.
///
/// For `naddr1…` IDs, checks both `naddr` (live community specs) and `event`
/// (e.g. `NBIP-01` Pinboards backward compatibility and NKBIP live event naddrs).
/// Unlisted naddrs return `None`, signalling the caller to fall through to the
/// generic relay-fetch path.
pub fn find(id: &str) -> Option<&'static SupportedSpec> {
    if id.starts_with("naddr") {
        return SUPPORTED_SPECS
            .iter()
            .find(|s| s.naddr == Some(id) || s.event == Some(id));
    }
    if id == "market-spec" {
        return SUPPORTED_SPECS
            .iter()
            .find(|s| s.spec_type == SpecType::Market);
    }
    let (prefix, number) = id.split_once('-')?;
    let spec_type = SpecType::from_prefix(prefix)?;
    SUPPORTED_SPECS
        .iter()
        .find(|s| s.spec_type == spec_type && s.number.eq_ignore_ascii_case(number))
}

/// Build the canonical upstream URL for a spec (used both by
/// `SupportedSpec::canonical_upstream_url` and by `spec_links.rs` to route
/// cross-references to unsupported specs to their authoritative origin).
///
/// - Official NIPs: GitHub `nostr-protocol/nips` with uppercase hex filenames (`5A.md`, `EE.md`).
/// - Cashu NUTs: `cashubtc/nuts`, mapping archived v1/v2 specs (`11`, `12`, `14`) to `legacy/{num}.md`.
/// - Blossom BUDs / Damus DIPs: official GitHub repos.
/// - NBIPs: `patrickulrich/nostr.blue` under `assets/docs/nips/nbip_{num}.md`.
/// - NKBIPs: looks up `NKBIP_CATALOG` and returns the in-app live event route `/{naddr}` so
///   reference-only specs (`05`, `07`) open directly inside `nostr.blue`.
pub fn upstream_url_for(spec_type: SpecType, number: &str) -> String {
    match spec_type {
        SpecType::Nip => format!("{NIP_URL_BASE}{}.md", number.to_ascii_uppercase()),
        SpecType::Nbip => format!("{NBIP_URL_BASE}nbip_{}.md", number.to_ascii_lowercase()),
        SpecType::Community => format!("{NBIP_URL_BASE}community_{}.md", number.to_ascii_lowercase()),
        SpecType::Nut => match number {
            "11" | "12" | "14" => format!("{NUT_URL_BASE}legacy/{number}.md"),
            _ => format!("{NUT_URL_BASE}{number}.md"),
        },
        SpecType::Bud => format!("{BUD_URL_BASE}{number}.md"),
        SpecType::Nkbip => {
            if let Some(entry) = find_nkbip_catalog(number) {
                format!("/{}", entry.naddr)
            } else {
                format!("https://wikistr.imwald.eu/nkbip-{number}")
            }
        }
        SpecType::Market => MARKET_SPEC_FILE_URL.to_string(),
        SpecType::Dip => format!("{DIP_URL_BASE}{number}.md"),
    }
}

/// Repo base URL for rewriting non-spec relative `.md` links (e.g. `error_codes.md`,
/// `suppl/21.md`, `tests/12-tests.md`) inside upstream spec documents.
pub const fn repo_base_url_for(spec_type: SpecType) -> Option<&'static str> {
    match spec_type {
        SpecType::Nip => Some(NIP_URL_BASE),
        SpecType::Nut => Some(NUT_URL_BASE),
        SpecType::Bud => Some(BUD_URL_BASE),
        SpecType::Dip => Some(DIP_URL_BASE),
        SpecType::Market => Some(MARKET_SPEC_REPO_BASE),
        SpecType::Nbip => Some(NBIP_URL_BASE),
        SpecType::Community | SpecType::Nkbip => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_find_nip() {
        let s = find("nip-01").expect("NIP-01 should be registered");
        assert_eq!(s.spec_type, SpecType::Nip);
        assert_eq!(s.number, "01");
        assert_eq!(s.title, "Basic protocol");
        assert_eq!(
            s.canonical_upstream_url().as_deref(),
            Some("https://github.com/nostr-protocol/nips/blob/master/01.md")
        );
    }

    #[test]
    fn test_find_nip_29_and_newly_added_nips() {
        assert_eq!(find("nip-29").map(|s| s.title), Some("Relay-based Groups"));
        assert!(find("nip-31").is_some(), "NIP-31 should be registered");
        assert!(find("nip-82").is_some(), "NIP-82 should be registered");
        assert_eq!(find("nip-82").and_then(|s| s.notes_file), Some("nip_82.md"));
        assert_eq!(find("nip-13").and_then(|s| s.notes_file), Some("nip_13.md"));
        assert_eq!(find("nip-14").and_then(|s| s.notes_file), Some("nip_14.md"));
        assert_eq!(find("nip-41").and_then(|s| s.notes_file), Some("nip_41.md"));
        assert_eq!(find("nip-43").and_then(|s| s.notes_file), Some("nip_43.md"));
        assert_eq!(find("nip-85").and_then(|s| s.notes_file), Some("nip_85.md"));
        assert_eq!(find("nip-86").and_then(|s| s.notes_file), Some("nip_86.md"));
        assert_eq!(find("nip-ac").and_then(|s| s.notes_file), Some("nip_AC.md"));
        assert_eq!(find("nip-b1").and_then(|s| s.notes_file), Some("nip_B1.md"));
        assert_eq!(find("nip-bc").and_then(|s| s.notes_file), Some("nip_BC.md"));
        assert_eq!(find("nip-ee").and_then(|s| s.notes_file), Some("nip_EE.md"));
        assert_eq!(
            find("nip-86").and_then(|s| s.canonical_upstream_url()),
            Some("https://github.com/nostr-protocol/nips/blob/master/86.md".to_string())
        );
    }

    #[test]
    fn test_find_nip_hex_case_insensitive_and_uppercase_upstream() {
        assert!(find("nip-c0").is_some());
        let c0 = find("nip-C0").unwrap();
        assert_eq!(
            c0.canonical_upstream_url().as_deref(),
            Some("https://github.com/nostr-protocol/nips/blob/master/C0.md")
        );
        assert_eq!(
            upstream_url_for(SpecType::Nip, "5a"),
            "https://github.com/nostr-protocol/nips/blob/master/5A.md"
        );
        assert_eq!(
            upstream_url_for(SpecType::Nip, "ee"),
            "https://github.com/nostr-protocol/nips/blob/master/EE.md"
        );
    }

    #[test]
    fn test_find_nut_and_legacy_urls() {
        assert_eq!(find("nut-00").map(|s| s.title), Some("Notation and Encoding"));
        assert_eq!(find("bud-01").map(|s| s.title), Some("Server requirements"));
        for legacy in ["11", "12", "14"] {
            let s = find(&format!("nut-{legacy}")).unwrap();
            assert_eq!(
                s.canonical_upstream_url().as_deref(),
                Some(format!("https://github.com/cashubtc/nuts/blob/main/legacy/{legacy}.md").as_str())
            );
        }
    }

    #[test]
    fn test_no_bare_directory_upstream_urls() {
        for spec in SUPPORTED_SPECS.iter() {
            if let Some(url) = spec.canonical_upstream_url() {
                assert!(
                    !url.ends_with("/blob/master/")
                        && !url.ends_with("/blob/main/")
                        && !url.ends_with("/buds/")
                        && !url.ends_with("/assets/docs/nips/"),
                    "spec {} has bare directory upstream URL: {url}",
                    spec.route_id()
                );
                assert!(
                    !url.contains("wikistr.com"),
                    "spec {} references lapsed wikistr.com: {url}",
                    spec.route_id()
                );
            }
        }
    }

    #[test]
    fn test_all_eight_nkbip_catalog_naddrs_decode_with_hints() {
        use nostr::event::Kind;
        use nostr::nips::nip19::{FromBech32, Nip19, Nip19Coordinate};

        assert_eq!(NKBIP_CATALOG.len(), 8);
        for entry in NKBIP_CATALOG {
            match Nip19::from_bech32(entry.naddr) {
                Ok(Nip19::Coordinate(Nip19Coordinate { coordinate, relays })) => {
                    assert_eq!(
                        coordinate.kind,
                        Kind::Custom(entry.spec_kind),
                        "NKBIP-{}: kind mismatch",
                        entry.number
                    );
                    assert_eq!(
                        coordinate.identifier,
                        format!("nkbip-{}", entry.number),
                        "NKBIP-{}: d-tag mismatch",
                        entry.number
                    );
                    assert_eq!(
                        coordinate.public_key.to_hex(),
                        NKBIP_MAINTAINER_PUBKEY,
                        "NKBIP-{}: author mismatch",
                        entry.number
                    );
                    assert!(
                        !relays.is_empty(),
                        "NKBIP-{}: expected non-empty relay hints",
                        entry.number
                    );
                }
                other => panic!("NKBIP-{}: expected coordinate, got {:?}", entry.number, other),
            }
            if entry.supported {
                let spec = find(&format!("nkbip-{}", entry.number))
                    .expect("supported NKBIP missing from SUPPORTED_SPECS");
                assert_eq!(spec.event, Some(entry.naddr));
            } else {
                assert!(
                    find(&format!("nkbip-{}", entry.number)).is_none(),
                    "unsupported NKBIP-{} must not be in SUPPORTED_SPECS",
                    entry.number
                );
                assert_eq!(
                    upstream_url_for(SpecType::Nkbip, entry.number),
                    format!("/{}", entry.naddr)
                );
            }
        }
    }

    #[test]
    fn test_nbips_and_pinboards_backward_compat() {
        let nbip1 = find("nbip-01").expect("NBIP-01 should be registered");
        assert_eq!(nbip1.spec_type, SpecType::Nbip);
        assert_eq!(nbip1.title, "Pinboards");
        assert_eq!(nbip1.badge(), "NBIP-01");
        assert_eq!(nbip1.route_id(), "nbip-01");
        assert_eq!(nbip1.event, Some(PINBOARDS_LIVE_NADDR));
        // Backward compatibility: looking up Pinboards' legacy naddr still finds NBIP-01.
        let via_naddr = find(PINBOARDS_LIVE_NADDR).expect("Pinboards naddr should still resolve");
        assert_eq!(via_naddr.route_id(), "nbip-01");

        assert!(find("nbip-02").is_some());
        assert!(find("nbip-03").is_some());
        assert!(find("nbip-04").is_some());
        assert!(find("nbip-05").is_some());
        assert!(find("nbip-06").is_none());
    }

    #[test]
    fn test_community_specs_registered_with_clean_badges() {
        let community: Vec<&SupportedSpec> = SUPPORTED_SPECS
            .iter()
            .filter(|s| s.spec_type == SpecType::Community)
            .collect();
        assert_eq!(community.len(), 14, "expected 14 Community specs");
        for spec in &community {
            assert_eq!(spec.badge(), "Community");
            assert!(
                spec.notes_file.is_some(),
                "Community spec {} should carry a local snapshot",
                spec.title
            );
        }
        let att = find("naddr1qvzqqqrcvypzp384u7n44r8rdq74988lqcmggww998jjg0rtzfd6dpufrxy9djk8qyfhwumn8ghj7un9d3shjtnyv9ujuct89uqqcct5w3jhxarpw35k7mnnaawl4h")
            .expect("Attestations community spec should resolve by naddr");
        assert_eq!(att.spec_type, SpecType::Community);
        assert!(find("community-radio").is_some());
        assert!(find("community-stories").is_some());
        assert!(find("community-recipes").is_some());
        assert!(find("community-entity-ratings").is_some());
        assert!(find("community-places").is_some());
        assert!(find("community-scruple-tips").is_some());
        assert!(find("community-clink").is_some());
        assert!(find("community-encrypted-push").is_some());
        assert!(find("community-mip-05").is_some());
        assert!(find("nip-03").is_some());
        assert!(find("nip-7d").is_some());
        assert!(find("nip-oa").is_some());
        assert!(find("community-5d").is_some());
        // Old fake NIP codes must no longer exist.
        for retired in ["nip-xx", "nip-yy", "nip-at", "nip-zz", "nip-ww"] {
            assert!(find(retired).is_none(), "retired code {retired} should be removed");
        }
    }

    #[test]
    fn test_unrecommended_nips_exact_set() {
        let mut legacy: Vec<&str> = SUPPORTED_SPECS
            .iter()
            .filter(|s| s.spec_type == SpecType::Nip && s.is_legacy())
            .map(|s| s.number)
            .collect();
        legacy.sort();
        assert_eq!(
            legacy,
            vec!["03", "04", "06", "15", "28", "31", "72", "90", "96", "EE"]
        );
    }

    #[test]
    fn test_find_market_spec() {
        let s = find("market-spec").expect("market-spec registered");
        assert_eq!(s.spec_type, SpecType::Market);
        assert_eq!(s.badge(), "Market Spec");
        assert_eq!(
            s.canonical_upstream_url().as_deref(),
            Some(MARKET_SPEC_FILE_URL)
        );
    }

    #[test]
    fn test_find_unknown_returns_none() {
        assert!(find("nip-35").is_none());
        assert!(find("nonsense").is_none());
        assert!(find("").is_none());
        assert!(find("naddr1xyz").is_none());
    }

    #[test]
    fn test_route_id_round_trip_and_uniqueness() {
        let mut ids: Vec<String> = SUPPORTED_SPECS.iter().map(|s| s.route_id()).collect();
        for spec in SUPPORTED_SPECS.iter() {
            let id = spec.route_id();
            let back = find(&id).expect("route_id should round-trip through find");
            assert_eq!(back.spec_type, spec.spec_type);
            assert_eq!(back.number, spec.number);
            assert!(
                spec.notes_file.is_some(),
                "every supported spec should have a bundled snapshot: {}",
                spec.route_id()
            );
        }
        ids.sort();
        let before = ids.len();
        ids.dedup();
        assert_eq!(ids.len(), before, "duplicate route IDs in registry");
    }

    #[test]
    fn test_registry_is_populated() {
        assert_eq!(SUPPORTED_SPECS.len(), 165);
    }

    #[test]
    fn test_find_spec_for_kind_matches_exact_and_range_and_omits_10096() {
        assert_eq!(find_spec_for_kind(1040).map(|s| s.route_id()).as_deref(), Some("nip-03"));
        assert_eq!(find_spec_for_kind(5300).map(|s| s.route_id()).as_deref(), Some("nip-90"));
        assert_eq!(find_spec_for_kind(30402).map(|s| s.route_id()).as_deref(), Some("nip-99"));
        assert_eq!(find_spec_for_kind(13534).map(|s| s.route_id()).as_deref(), Some("nip-43"));
        assert_eq!(find_spec_for_kind(21059).map(|s| s.route_id()).as_deref(), Some("nip-AC"));
        assert_eq!(find_spec_for_kind(25050).map(|s| s.route_id()).as_deref(), Some("nip-AC"));
        assert_eq!(find_spec_for_kind(10058).map(|s| s.route_id()).as_deref(), Some("nip-B1"));
        assert_eq!(find_spec_for_kind(9736).map(|s| s.route_id()).as_deref(), Some("nip-B1"));
        assert_eq!(find_spec_for_kind(8333).map(|s| s.route_id()).as_deref(), Some("nip-BC"));
        assert_eq!(find_spec_for_kind(21001).map(|s| s.route_id()).as_deref(), Some("community-clink"));
        assert_eq!(find_spec_for_kind(3079).map(|s| s.route_id()).as_deref(), Some("community-encrypted-push"));
        assert_eq!(find_spec_for_kind(446).map(|s| s.route_id()).as_deref(), Some("community-mip-05"));
        assert!(find("nip-96").and_then(|s| s.kinds).is_none());
        assert!(find_spec_for_kind(10096).is_none());
    }
}
