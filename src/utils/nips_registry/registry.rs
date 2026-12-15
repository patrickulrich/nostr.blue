//! Hardcoded registry of protocol specifications supported by nostr.blue.
//!
//! This is the single source of truth for the "Our NIPs" tab on the `/nips`
//! page. Each entry maps to a route at `/nips/<route_id>` rendered by
//! `nip_detail.rs`.
//!
//! To add rich per-spec implementation notes for a spec:
//!   1. Create `assets/docs/nips/<file>.md` (e.g. `assets/docs/nips/nip_01.md`).
//!   2. Flip the matching entry's `notes_file` field from `None` to
//!      `Some("nip_01.md")`.
//!
//! Markdown bodies are bundled as external Dioxus assets (not `include_str!`ed
//! into the binary) and fetched lazily on demand with an in-memory cache.
//! Until `notes_file` is set, the detail page renders a stub with the upstream link.

use dioxus::prelude::*;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// External bundled directory containing the 129 per-spec markdown files.
/// Keeps ~805 KiB of markdown out of the compiled WASM `.rodata` section while
/// working across web (`fetch`), desktop (bundle fs), and Android (`AssetManager`).
static NIPS_DOCS_DIR: Asset = asset!("/assets/docs/nips");

static NOTES_CACHE: OnceLock<Mutex<HashMap<&'static str, String>>> = OnceLock::new();

fn notes_cache() -> &'static Mutex<HashMap<&'static str, String>> {
    NOTES_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The kind of protocol specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpecType {
    Nip,
    Nut,
    Bud,
    Nkbip,
    Market,
    Dip,
}

impl SpecType {
    /// Lowercase prefix used in route IDs and card badges (e.g. `"nip"`, `"nut"`).
    pub const fn prefix(self) -> &'static str {
        match self {
            SpecType::Nip => "nip",
            SpecType::Nut => "nut",
            SpecType::Bud => "bud",
            SpecType::Nkbip => "nkbip",
            SpecType::Market => "market",
            SpecType::Dip => "dip",
        }
    }

    /// Human-readable label shown in filter chips and card badges.
    pub const fn label(self) -> &'static str {
        match self {
            SpecType::Nip => "NIP",
            SpecType::Nut => "NUT",
            SpecType::Bud => "BUD",
            SpecType::Nkbip => "NKBIP",
            SpecType::Market => "Market Spec",
            SpecType::Dip => "DIP",
        }
    }

    /// Plural label for filter chips.
    pub const fn label_plural(self) -> &'static str {
        match self {
            SpecType::Nip => "NIPs",
            SpecType::Nut => "NUTs",
            SpecType::Bud => "BUDs",
            SpecType::Nkbip => "NKBIPs",
            SpecType::Market => "Market",
            SpecType::Dip => "DIPs",
        }
    }

    /// Parse a route-ID prefix back into a `SpecType`.
    pub fn from_prefix(prefix: &str) -> Option<Self> {
        match prefix {
            "nip" => Some(SpecType::Nip),
            "nut" => Some(SpecType::Nut),
            "bud" => Some(SpecType::Bud),
            "nkbip" => Some(SpecType::Nkbip),
            "market" => Some(SpecType::Market),
            "dip" => Some(SpecType::Dip),
            _ => None,
        }
    }
}

/// One supported specification entry.
///
/// `notes_file` names an optional markdown file under `assets/docs/nips/`
/// loaded lazily when opening the spec detail page. `None` means the detail
/// page falls back to a stub with the upstream link.
///
/// `naddr` optionally marks an entry whose content lives in a Nostr addressable
/// event (a "custom NIP" promoted to the supported grid). When set, `route_id`
/// returns the naddr so the detail page fetches live content from relays instead
/// of loading `notes_file`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SupportedSpec {
    pub spec_type: SpecType,
    /// Spec number without prefix (e.g. `"01"`, `"C7"`). Empty for Market.
    pub number: &'static str,
    pub title: &'static str,
    /// Optional related kind numbers (mostly NKBIPs).
    pub kinds: Option<&'static str>,
    /// Canonical upstream URL for the spec.
    pub upstream_url: &'static str,
    /// Optional filename under `assets/docs/nips/` (e.g. `"nip_01.md"`).
    pub notes_file: Option<&'static str>,
    /// Optional naddr of a relay-hosted custom NIP promoted to the supported grid.
    /// When `Some`, the detail page renders live relay content instead of `notes`.
    pub naddr: Option<&'static str>,
    /// Address of the addressable event that holds the spec's current text.
    /// Reference data; nothing fetches it at runtime.
    pub event: Option<&'static str>,
}

impl SupportedSpec {
    /// The route ID used in `Route::NipDetail { nip_id }`.
    pub fn route_id(&self) -> String {
        if let Some(naddr) = self.naddr {
            return naddr.to_string();
        }
        match self.spec_type {
            SpecType::Market => "market-spec".to_string(),
            _ => format!("{}-{}", self.spec_type.prefix(), self.number),
        }
    }

    /// Badge text shown on a card (e.g. `"NIP-01"`, `"Market Spec"`).
    pub fn badge(&self) -> String {
        match self.spec_type {
            SpecType::Market => "Market Spec".to_string(),
            _ => format!("{}-{}", self.spec_type.label(), self.number),
        }
    }
}

const NIP_URL_BASE: &str = "https://github.com/nostr-protocol/nips/blob/master/";
const NUT_URL_BASE: &str = "https://github.com/cashubtc/nuts/blob/main/";
const BUD_URL_BASE: &str = "https://github.com/hzrd149/blossom/blob/master/buds/";
const DIP_URL_BASE: &str = "https://github.com/damus-io/dips/blob/master/";

const fn nip_entry(num: &'static str, title: &'static str, notes_file: Option<&'static str>) -> SupportedSpec {
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: num,
        title,
        kinds: None,
        upstream_url: NIP_URL_BASE,
        notes_file,
        naddr: None,
        event: None,
    }
}

const fn nut_entry(num: &'static str, title: &'static str, notes_file: Option<&'static str>) -> SupportedSpec {
    SupportedSpec {
        spec_type: SpecType::Nut,
        number: num,
        title,
        kinds: None,
        upstream_url: NUT_URL_BASE,
        notes_file,
        naddr: None,
        event: None,
    }
}

const fn bud_entry(num: &'static str, title: &'static str, notes_file: Option<&'static str>) -> SupportedSpec {
    SupportedSpec {
        spec_type: SpecType::Bud,
        number: num,
        title,
        kinds: None,
        upstream_url: BUD_URL_BASE,
        notes_file,
        naddr: None,
        event: None,
    }
}

const fn dip_entry(num: &'static str, title: &'static str, notes_file: Option<&'static str>) -> SupportedSpec {
    SupportedSpec {
        spec_type: SpecType::Dip,
        number: num,
        title,
        kinds: None,
        upstream_url: DIP_URL_BASE,
        notes_file,
        naddr: None,
        event: None,
    }
}

/// All protocol specifications supported by nostr.blue.
///
/// Seeded from the README support tables. This is the source of truth —
/// update this list (and the README tables) when support changes.
pub const SUPPORTED_SPECS: &[SupportedSpec] = &[
    // --- NIPs ---
    nip_entry("01", "Basic protocol", Some("nip_01.md")),
    nip_entry("02", "Follow List", Some("nip_02.md")),
    nip_entry("04", "Encrypted DM (legacy)", Some("nip_04.md")),
    nip_entry("05", "DNS Identifiers", Some("nip_05.md")),
    nip_entry("06", "Key derivation from mnemonic", Some("nip_06.md")),
    nip_entry("07", "Browser extension signing", Some("nip_07.md")),
    nip_entry("09", "Event Deletion", Some("nip_09.md")),
    nip_entry("10", "Text Notes and Threads", Some("nip_10.md")),
    nip_entry("11", "Relay Information Document", Some("nip_11.md")),
    nip_entry("13", "Proof of Work", None),
    nip_entry("14", "Subject tag", None),
    nip_entry("17", "Private Direct Messages", Some("nip_17.md")),
    nip_entry("18", "Reposts", Some("nip_18.md")),
    nip_entry("19", "bech32 identifiers", Some("nip_19.md")),
    nip_entry("21", "nostr: URI scheme", Some("nip_21.md")),
    nip_entry("22", "Comments", Some("nip_22.md")),
    nip_entry("23", "Long-form Content", Some("nip_23.md")),
    nip_entry("24", "Extra metadata fields", Some("nip_24.md")),
    nip_entry("25", "Reactions", Some("nip_25.md")),
    nip_entry("27", "Text Note References", Some("nip_27.md")),
    nip_entry("28", "Public Chat", Some("nip_28.md")),
    nip_entry("29", "Relay-based Groups", Some("nip_29.md")),
    nip_entry("30", "Custom Emoji", Some("nip_30.md")),
    nip_entry("32", "Labeling", Some("nip_32.md")),
    nip_entry("34", "Git stuff", Some("nip_34.md")),
    nip_entry("36", "Sensitive Content", Some("nip_36.md")),
    nip_entry("37", "Draft Events", Some("nip_37.md")),
    nip_entry("38", "User Statuses", Some("nip_38.md")),
    nip_entry("39", "External Identities", Some("nip_39.md")),
    nip_entry("40", "Expiration Timestamp", Some("nip_40.md")),
    nip_entry("41", "Editable Short Notes", None),
    nip_entry("42", "Client Auth to Relays", Some("nip_42.md")),
    nip_entry("44", "Encrypted Payloads", Some("nip_44.md")),
    nip_entry("45", "Counting results", Some("nip_45.md")),
    nip_entry("46", "Remote Signing", Some("nip_46.md")),
    nip_entry("47", "Wallet Connect", Some("nip_47.md")),
    nip_entry("48", "Proxy Tags", Some("nip_48.md")),
    nip_entry("49", "Private Key Encryption", Some("nip_49.md")),
    nip_entry("50", "Search Capability", Some("nip_50.md")),
    nip_entry("51", "Lists", Some("nip_51.md")),
    nip_entry("52", "Calendar Events", Some("nip_52.md")),
    nip_entry("53", "Live Activities", Some("nip_53.md")),
    nip_entry("54", "Wiki", Some("nip_54.md")),
    nip_entry("55", "Android Signer Application", Some("nip_55.md")),
    nip_entry("56", "Reporting", Some("nip_56.md")),
    nip_entry("57", "Lightning Zaps", Some("nip_57.md")),
    nip_entry("58", "Badges", Some("nip_58.md")),
    nip_entry("59", "Gift Wrap", Some("nip_59.md")),
    nip_entry("60", "Cashu Wallet", Some("nip_60.md")),
    nip_entry("61", "Nutzaps", Some("nip_61.md")),
    nip_entry("62", "Request to Vanish", Some("nip_62.md")),
    nip_entry("64", "Chess (PGN)", Some("nip_64.md")),
    nip_entry("65", "Relay List Metadata", Some("nip_65.md")),
    nip_entry("66", "Relay Discovery", Some("nip_66.md")),
    nip_entry("68", "Picture-first feeds", Some("nip_68.md")),
    nip_entry("69", "P2P Order events", Some("nip_69.md")),
    nip_entry("70", "Protected Events", Some("nip_70.md")),
    nip_entry("71", "Video Events", Some("nip_71.md")),
    nip_entry("72", "Moderated Communities", Some("nip_72.md")),
    nip_entry("73", "External Content IDs", Some("nip_73.md")),
    nip_entry("75", "Zap Goals", Some("nip_75.md")),
    nip_entry("77", "Negentropy Syncing", Some("nip_77.md")),
    nip_entry("78", "App-specific data", Some("nip_78.md")),
    nip_entry("84", "Highlights", Some("nip_84.md")),
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "85",
        title: "Trusted Assertions",
        kinds: Some("10040, 30382"),
        upstream_url: NIP_URL_BASE,
        notes_file: None,
        naddr: None,
        event: None,
    },
    nip_entry("87", "Mint Discoverability", Some("nip_87.md")),
    nip_entry("88", "Polls", Some("nip_88.md")),
    nip_entry("89", "App Handlers", Some("nip_89.md")),
    nip_entry("90", "Data Vending Machines", Some("nip_90.md")),
    nip_entry("92", "Media Attachments", Some("nip_92.md")),
    nip_entry("94", "File Metadata", Some("nip_94.md")),
    nip_entry("96", "HTTP File Storage", Some("nip_96.md")),
    nip_entry("98", "HTTP Auth", Some("nip_98.md")),
    nip_entry("99", "Classified Listings", Some("nip_99.md")),
    // NIP-101e Fitness Workouts (draft): kind-1301 workout records in the
    // two observed wire forms (verb-tag activity form, template-coordinate
    // strength form), plus kind-33401 exercise templates (rendered via
    // coordinate references). The embedded notes are the spec reference.
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "101e",
        title: "Fitness Workouts",
        kinds: Some("1301, 33401"),
        upstream_url: "",
        notes_file: Some("nip_101e.md"),
        naddr: None,
        event: None,
    },
    nip_entry("A0", "Voice Messages", Some("nip_A0.md")),
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "A3",
        title: "Payment Targets (payto)",
        kinds: Some("10133"),
        upstream_url: NIP_URL_BASE,
        notes_file: Some("nip_A3.md"),
        naddr: None,
        event: None,
    },
    nip_entry("B0", "Web Bookmarks", Some("nip_B0.md")),
    nip_entry("B7", "Blossom", Some("nip_B7.md")),
    nip_entry("C0", "Code Snippets", Some("nip_C0.md")),
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "EE",
        title: "E2EE MLS Protocol",
        kinds: Some("30443, 443, 444, 445, 10051"),
        upstream_url: NIP_URL_BASE,
        notes_file: None,
        naddr: None,
        event: None,
    },
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "5A",
        title: "Static Websites (nsites)",
        kinds: Some("15128, 35128"),
        upstream_url: NIP_URL_BASE,
        notes_file: Some("nip_5A.md"),
        naddr: None,
        event: None,
    },
    // NIP-F4 Podcasts. nostr.blue reads both the official NIP-F4 kinds and the
    // legacy custom-NIP scheme ("podcast-episodes-and-trailers", kinds 30054 +
    // 30078), which is superseded by NIP-F4. Subscriptions remain on NIP-51
    // kind 30003 (d="podcast-subscriptions").
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "F4",
        title: "Podcasts",
        kinds: Some("54, 10154, 10164, 10054"),
        upstream_url: NIP_URL_BASE,
        notes_file: Some("nip_F4.md"),
        naddr: None,
        event: None,
    },
    // Custom NIP promoted to the supported grid: content is fetched live from
    // the naddr event (kind 30067/39067 pinboard system), so no embedded notes.
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "XX",
        title: "Pinboards",
        kinds: Some("30067, 39067"),
        upstream_url: "",
        notes_file: None,
        naddr: Some(
            "naddr1qqyhq6twvfhkzunywvpzqr6k8l3vlhccpjcsgkrtjkrnx7dqc87ul0psr2qvsf2lx0g47quaqvzqqqrcvy6s9gd8",
        ),
        event: None,
    },
    // The meta-spec for custom NIPs itself (kind 30817 "NIPs on Nostr").
    // Defines the community-authored NIP format; content is fetched live.
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "YY",
        title: "NIPs on Nostr",
        kinds: Some("30817"),
        upstream_url: "",
        notes_file: None,
        naddr: Some(
            "naddr1qvzqqqrcvypzqprpljlvcnpnw3pejvkkhrc3y6wvmd7vjuad0fg2ud3dky66gaxaqqxku6tswvkk7m3ddehhxarjqk4nmy",
        ),
        event: None,
    },
    // nostr.blue music specs (community NIPs defining the music kinds below).
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "ZZ",
        title: "Music Tracks",
        kinds: Some("36787"),
        upstream_url: "",
        notes_file: None,
        naddr: Some(
            "naddr1qqxx6atnd93j6arjv93kkuczyqduwzspfzelx9k6x0lrez0j8cl8rtz0lxvqylk8z2ustnfy76jpzqcyqqq8scgyxv0z4",
        ),
        event: None,
    },
    SupportedSpec {
        spec_type: SpecType::Nip,
        number: "WW",
        title: "Music Playlists",
        kinds: Some("34139"),
        upstream_url: "",
        notes_file: None,
        naddr: Some(
            "naddr1qqsx6atnd93j6urvv9ukc6tnw3ej6amfw35z6urr95erqtt8w45kguczyrmey2s2mvl6fhd9am92vtm00mnpt8ml2hsgqdngd35wpquzcdrcsqcyqqq8scg50w9jj",
        ),
        event: None,
    },
    // --- NUTs (Cashu) ---
    nut_entry("00", "Notation and Encoding", Some("nut_00.md")),
    nut_entry("01", "Mint public keys", Some("nut_01.md")),
    nut_entry("02", "Keysets and fees", Some("nut_02.md")),
    nut_entry("03", "Swapping tokens", Some("nut_03.md")),
    nut_entry("04", "Minting tokens", Some("nut_04.md")),
    nut_entry("05", "Melting tokens", Some("nut_05.md")),
    nut_entry("06", "Mint info", Some("nut_06.md")),
    nut_entry("07", "Token state check", Some("nut_07.md")),
    nut_entry("08", "Overpaid fees", Some("nut_08.md")),
    nut_entry("09", "Signature restore", Some("nut_09.md")),
    nut_entry("10", "Spending conditions", Some("nut_10.md")),
    nut_entry("11", "P2PK", Some("nut_11.md")),
    nut_entry("12", "DLEQ proofs", Some("nut_12.md")),
    nut_entry("13", "Deterministic secrets", Some("nut_13.md")),
    nut_entry("14", "HTLCs", Some("nut_14.md")),
    nut_entry("15", "Multi-path payments", Some("nut_15.md")),
    // NUT-16: tokens render as static QR (single frame) or animated
    // ur:bytes fountain frames (cdk's TokenUrEncoder/Decoder); the receive
    // modal's live camera scanner reassembles animated codes in real time.
    nut_entry("16", "Animated QR codes", Some("nut_16.md")),
    nut_entry("17", "WebSocket subscriptions", Some("nut_17.md")),
    nut_entry("18", "Payment requests", Some("nut_18.md")),
    nut_entry("19", "Cached responses", Some("nut_19.md")),
    // NUT-20: mint support is detected and surfaced in the mint details UI;
    // response-level quote-signature verification is cdk 0.18-era and lands
    // with that upgrade.
    nut_entry("20", "Signature on mint quote", Some("nut_20.md")),
    nut_entry("21", "Clear authentication", Some("nut_21.md")),
    nut_entry("22", "Blind authentication", Some("nut_22.md")),
    nut_entry("23", "Payment Method: BOLT11", Some("nut_23.md")),
    // NUT-24 client side: 402 X-Cashu/X-Lightning challenges from BUD-07
    // Blossom flows, paid via the Cashu wallet or WebLN with proof retry.
    nut_entry("24", "HTTP 402 Payment Required", Some("nut_24.md")),
    // NUT-25 client side: the Lightning send flow accepts lno1 offers (and
    // bitcoin:…?lightning= BIP-321 URIs), quoting + melting via the bolt12
    // method with amountless-offer support. Mint support is detected from
    // the nut04/nut05 method lists (no dedicated NUT-06 field exists).
    nut_entry("25", "Payment Method: BOLT12", Some("nut_25.md")),
    nut_entry("26", "Payment Request Bech32m Encoding", Some("nut_26.md")),
    // NUT-27 mint-list backup: kind-30078 `mint-list` event under
    // seed-derived keys (stores/cashu/mint_backup.rs).
    nut_entry("27", "Nostr Mint Backup", Some("nut_27.md")),
    nut_entry("28", "Pay-to-Blinded-Key (P2BK)", Some("nut_28.md")),
    nut_entry("29", "Batched Minting", Some("nut_29.md")),
    // NUT-30 client side: on-chain deposit (address + paid/issued tracking +
    // minting the confirmed difference) and withdrawal (fee-option menu +
    // async melt) in the On-Chain modal; capability-gated on the mint's
    // nut04/nut05 method lists — no production mint runs a BDK backend yet.
    nut_entry("30", "Payment Method: Onchain", Some("nut_30.md")),
    // --- BUDs (Blossom) ---
    bud_entry("01", "Server requirements", Some("bud_01.md")),
    bud_entry("02", "Blob upload", Some("bud_02.md")),
    bud_entry("03", "User Server List", Some("bud_03.md")),
    bud_entry("04", "Mirroring blobs", Some("bud_04.md")),
    bud_entry("05", "Media optimization", Some("bud_05.md")),
    bud_entry("06", "Upload requirements", Some("bud_06.md")),
    bud_entry("07", "Paid upload and download", Some("bud_07.md")),
    bud_entry("08", "Nostr File Metadata Tags", Some("bud_08.md")),
    bud_entry("09", "Blob Report", Some("bud_09.md")),
    bud_entry("10", "Blossom URI Schema", Some("bud_10.md")),
    bud_entry("11", "Nostr Authorization", Some("bud_11.md")),
    bud_entry("12", "Blob management", Some("bud_12.md")),
    // --- NKBIPs ---
    SupportedSpec {
        spec_type: SpecType::Nkbip,
        number: "01",
        title: "Curated Publications",
        kinds: Some("30040, 30041"),
        upstream_url: "https://github.com/limina1/NKBIPs",
        notes_file: Some("nkbip_01.md"),
        naddr: None,
        event: Some(
            "naddr1qvzqqqrcvypzplfq3m5v3u5r0q9f255fdeyz8nyac6lagssx8zy4wugxjs8ajf7pqy2hwumn8ghj7un9d3shjtnyd968gmewwp6kyqghwaehxw309aex2mrp0yhxgun9v9kkjarg9e6x7qqgde4ky6ts95crzcsyn4q",
        ),
    },
    SupportedSpec {
        spec_type: SpecType::Nkbip,
        number: "02",
        title: "Vector Embeddings",
        kinds: Some("1987"),
        upstream_url: "https://github.com/limina1/NKBIPs",
        notes_file: Some("nkbip_02.md"),
        naddr: None,
        event: Some(
            "naddr1qqyxu6mzd9cz6vpjqgs06gywary09qmcp2249ztwfq3ue8wxhl2yyp3c39thzp55plvj0sgrqsqqq7rz2zsdd8",
        ),
    },
    SupportedSpec {
        spec_type: SpecType::Nkbip,
        number: "03",
        title: "Citations",
        kinds: Some("30, 31, 32, 33"),
        upstream_url: "https://github.com/limina1/NKBIPs",
        notes_file: Some("nkbip_03.md"),
        naddr: None,
        event: Some(
            "naddr1qvzqqqrcvypzplfq3m5v3u5r0q9f255fdeyz8nyac6lagssx8zy4wugxjs8ajf7pqy2hwumn8ghj7un9d3shjtnyd968gmewwp6kyqghwaehxw309aex2mrp0yhxgun9v9kkjarg9e6x7qqgde4ky6ts95crxh6x466",
        ),
    },
    SupportedSpec {
        spec_type: SpecType::Nkbip,
        number: "04",
        title: "Directory System",
        kinds: Some("30042-30045"),
        upstream_url: "https://github.com/limina1/NKBIPs",
        notes_file: Some("nkbip_04.md"),
        naddr: None,
        event: Some(
            "naddr1qvzqqqrcvypzplfq3m5v3u5r0q9f255fdeyz8nyac6lagssx8zy4wugxjs8ajf7pqy2hwumn8ghj7un9d3shjtnyd968gmewwp6kyqghwaehxw309aex2mrp0yhxgun9v9kkjarg9e6x7qqgde4ky6ts95crg4ppucs",
        ),
    },
    SupportedSpec {
        spec_type: SpecType::Nkbip,
        number: "06",
        title: "Nostr MIME Types",
        kinds: Some("M tag"),
        upstream_url: "https://github.com/limina1/NKBIPs",
        notes_file: Some("nkbip_06.md"),
        naddr: None,
        event: Some(
            "naddr1qqyxu6mzd9cz6vpkqgs06gywary09qmcp2249ztwfq3ue8wxhl2yyp3c39thzp55plvj0sgrqsqqq7rzl4h0rj",
        ),
    },
    SupportedSpec {
        spec_type: SpecType::Nkbip,
        number: "08",
        title: "Book Wikilinks",
        kinds: Some("book:: macro"),
        upstream_url: "https://github.com/limina1/NKBIPs",
        notes_file: Some("nkbip_08.md"),
        naddr: None,
        event: Some(
            "naddr1qqyxu6mzd9cz6vpcqgs06gywary09qmcp2249ztwfq3ue8wxhl2yyp3c39thzp55plvj0sgrqsqqq7rzh6fgk6",
        ),
    },
    // --- DIPs (Damus Improvement Proposals) ---
    dip_entry("03", "Private Zaps", Some("dip_03.md")),
    // --- Market spec ---
    SupportedSpec {
        spec_type: SpecType::Market,
        number: "",
        title: "NIP-99 Marketplace Specification",
        kinds: None,
        upstream_url: "https://github.com/GammaMarkets/market-spec",
        notes_file: Some("market_spec.md"),
        naddr: None,
        event: None,
    },
];

/// Lazy-load the markdown body for a supported spec from the bundled
/// `/assets/docs/nips` directory, caching loaded specs in memory for instant
/// repeat opens.
pub async fn load_spec_notes(spec: &SupportedSpec) -> Result<Option<String>, String> {
    let Some(filename) = spec.notes_file else {
        return Ok(None);
    };
    if let Ok(cache) = notes_cache().lock()
        && let Some(cached) = cache.get(filename) {
            return Ok(Some(cached.clone()));
        }
    let asset_url = format!("{NIPS_DOCS_DIR}/{filename}");
    let content = crate::platform::dom::read_bundled_text_asset(&asset_url).await?;
    if let Ok(mut cache) = notes_cache().lock() {
        cache.insert(filename, content.clone());
    }
    Ok(Some(content))
}

/// All supported specs.
pub fn all() -> &'static [SupportedSpec] {
    SUPPORTED_SPECS
}

/// Resolve a route ID (e.g. `"nip-01"`, `"nut-00"`, `"market-spec"`) to a spec.
///
/// For `naddr1…` IDs, returns the matching listed custom NIP only if its naddr
/// is registered in `SUPPORTED_SPECS`; unlisted naddrs return `None`, signalling
/// the caller to fall through to the generic relay-fetch path.
pub fn find(id: &str) -> Option<&'static SupportedSpec> {
    if id.starts_with("naddr") {
        return SUPPORTED_SPECS.iter().find(|s| s.naddr.is_some_and(|n| n == id));
    }
    if id == "market-spec" {
        return SUPPORTED_SPECS.iter().find(|s| s.spec_type == SpecType::Market);
    }
    let (prefix, number) = id.split_once('-')?;
    let spec_type = SpecType::from_prefix(prefix)?;
    SUPPORTED_SPECS
        .iter()
        .find(|s| s.spec_type == spec_type && s.number.eq_ignore_ascii_case(number))
}

/// Build the canonical upstream URL for a spec we don't support.
///
/// Used by the spec-link rewriter (`spec_links::rewrite_spec_link_html`) to route
/// cross-references to unsupported specs out to their authoritative source:
/// GitHub for NIPs/NUTs/BUDs, the nostr.blue wiki for NKBIPs (unchanged
/// routing), and the market-spec repo for the marketplace spec. For NKBIPs the
/// wiki link stays the upstream URL; [`SupportedSpec::event`] separately
/// records the addressable event that holds a supported spec's current text.
pub fn upstream_url_for(spec_type: SpecType, number: &str) -> String {
    match spec_type {
        SpecType::Nip => format!("{NIP_URL_BASE}{number}.md"),
        SpecType::Nut => format!("{NUT_URL_BASE}{number}.md"),
        SpecType::Bud => format!("{BUD_URL_BASE}{number}.md"),
        SpecType::Nkbip => format!("https://nostr.blue/wiki/nkbip-{number}"),
        SpecType::Market => "https://github.com/GammaMarkets/market-spec".to_string(),
        SpecType::Dip => format!("{DIP_URL_BASE}{number}.md"),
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
        assert!(s.upstream_url.contains("nostr-protocol/nips"));
    }

    #[test]
    fn test_find_nip_29() {
        let s = find("nip-29").expect("NIP-29 should be registered");
        assert_eq!(s.spec_type, SpecType::Nip);
        assert_eq!(s.number, "29");
        assert_eq!(s.title, "Relay-based Groups");
        assert!(s.upstream_url.contains("nostr-protocol/nips"));
    }

    #[test]
    fn test_find_nip_hex_case_insensitive() {
        // Route IDs are lowercase by convention but lookup should tolerate either casing.
        assert!(find("nip-c0").is_some());
        assert!(find("nip-C0").is_some());
    }

    #[test]
    fn test_find_nut_and_bud() {
        assert_eq!(find("nut-00").map(|s| s.title), Some("Notation and Encoding"));
        assert_eq!(find("bud-01").map(|s| s.title), Some("Server requirements"));
    }

    #[test]
    fn test_find_nkbip_carries_kinds() {
        let s = find("nkbip-01").expect("NKBIP-01 registered");
        assert_eq!(s.kinds, Some("30040, 30041"));
    }

    #[test]
    fn test_nkbip_event_references_decode() {
        use nostr::event::Kind;
        use nostr::nips::nip19::{FromBech32, Nip19, Nip19Coordinate};

        // Every `event` reference decodes to a kind 30817/30818 coordinate
        // whose identifier matches the spec's number. Reference data only —
        // nothing fetches these at runtime.
        let mut checked = 0;
        for spec in SUPPORTED_SPECS.iter().filter(|s| s.event.is_some()) {
            let reference = spec.event.unwrap();
            match Nip19::from_bech32(reference) {
                Ok(Nip19::Coordinate(Nip19Coordinate { coordinate, .. })) => {
                    assert!(
                        coordinate.kind == Kind::Custom(30817) || coordinate.kind == Kind::Custom(30818),
                        "{}: unexpected kind {:?}",
                        spec.number,
                        coordinate.kind
                    );
                    assert_eq!(
                        coordinate.identifier,
                        format!("nkbip-{}", spec.number),
                        "{}: identifier mismatch",
                        spec.number
                    );
                }
                other => panic!("{}: expected a coordinate, got {:?}", spec.number, other),
            }
            assert_eq!(spec.spec_type, SpecType::Nkbip);
            assert!(spec.upstream_url.contains("limina1/NKBIPs"), "{}: series origin", spec.number);
            checked += 1;
        }
        assert_eq!(checked, 6, "expected six NKBIP event references");
    }

    #[test]
    fn test_find_market_spec() {
        let s = find("market-spec").expect("market-spec registered");
        assert_eq!(s.spec_type, SpecType::Market);
        assert!(s.badge().contains("Market"));
    }

    #[test]
    fn test_find_unknown_returns_none() {
        // NIP-03 (OpenTimestamps) and NIP-35 (Torrents) are not supported by nostr.blue.
        assert!(find("nip-03").is_none());
        assert!(find("nip-35").is_none());
        assert!(find("nonsense").is_none());
        assert!(find("").is_none());
        // Supported entries synced with protocol crates.
        assert!(find("nip-13").is_some());
        assert!(find("nip-32").is_some());
        assert!(find("nip-85").is_some());
        assert!(find("nip-89").is_some());
        assert!(find("nip-ee").is_some());
    }

    #[test]
    fn test_find_naddr_returns_none() {
        // Unlisted custom NIPs (naddr not in SUPPORTED_SPECS) fall through to the
        // generic relay-fetch path. Listed naddrs are resolved by test_find_pinboard below.
        assert!(find("naddr1xyz").is_none());
    }

    #[test]
    fn test_find_pinboard() {
        // The Pinboards custom NIP is listed in the registry via its naddr.
        let pin = SUPPORTED_SPECS
            .iter()
            .find(|s| s.naddr.is_some())
            .expect("a listed naddr spec should exist");
        let id = pin.route_id();
        assert!(id.starts_with("naddr"), "route_id should be the naddr");
        assert_eq!(pin.spec_type, SpecType::Nip);
        assert_eq!(pin.title, "Pinboards");
        let back = find(&id).expect("listed naddr should round-trip through find");
        assert_eq!(back.title, "Pinboards");
    }

    #[test]
    fn test_route_id_round_trip() {
        for spec in SUPPORTED_SPECS.iter() {
            let id = spec.route_id();
            let back = find(&id).expect("route_id should round-trip through find");
            assert_eq!(back.spec_type, spec.spec_type);
            assert_eq!(back.number, spec.number);
        }
    }

    #[test]
    fn test_no_duplicate_route_ids() {
        let mut ids: Vec<String> = SUPPORTED_SPECS.iter().map(|s| s.route_id()).collect();
        ids.sort();
        let before = ids.len();
        ids.dedup();
        assert_eq!(ids.len(), before, "duplicate route IDs in registry");
    }

    #[test]
    fn test_registry_is_populated() {
        assert!(
            SUPPORTED_SPECS.len() >= 80,
            "expected a broad registry, got {}",
            SUPPORTED_SPECS.len()
        );
    }

    #[test]
    fn test_all_notes_files_exist_and_are_synced_on_disk() {
        use std::collections::HashSet;
        use std::path::Path;

        let docs_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/docs/nips");
        assert!(docs_dir.is_dir(), "assets/docs/nips directory missing");

        let mut referenced = HashSet::new();
        for spec in SUPPORTED_SPECS.iter() {
            if let Some(file) = spec.notes_file {
                assert!(
                    referenced.insert(file),
                    "duplicate notes_file entry in SUPPORTED_SPECS: {file}"
                );
                let full_path = docs_dir.join(file);
                let text = std::fs::read_to_string(&full_path)
                    .unwrap_or_else(|e| panic!("missing or unreadable spec doc {}: {e}", full_path.display()));
                assert!(
                    !text.trim().is_empty(),
                    "spec doc {} is empty",
                    full_path.display()
                );
            }
        }
        assert_eq!(referenced.len(), 129, "expected 129 spec markdown files");

        let mut on_disk = HashSet::new();
        for entry in std::fs::read_dir(&docs_dir).expect("read assets/docs/nips") {
            let entry = entry.expect("dir entry");
            let name = entry.file_name().to_string_lossy().to_string();
            if name == "README.md" || !name.ends_with(".md") {
                continue;
            }
            on_disk.insert(name);
        }
        let orphans: Vec<&String> = on_disk
            .iter()
            .filter(|name| !referenced.contains(name.as_str()))
            .collect();
        assert!(
            orphans.is_empty(),
            "unreferenced markdown files in assets/docs/nips: {orphans:?}"
        );
    }
}
