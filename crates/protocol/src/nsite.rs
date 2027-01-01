//! NIP-5A Static Websites (`15128`/`35128`/`5128`) & NIP-5D Interactive Napplets
//! (`15129`/`35129`/`5129`).
//!
//! Pure protocol types, strict path validation, deterministic aggregate `x`
//! verification, capability declarations (`R` required / `O` optional),
//! conventional icon resolution, and `naddr`/coordinate parsing.

use std::collections::BTreeMap;

use nostr::event::{Event, Kind, Tag};
use nostr::nips::nip01::Coordinate;
use nostr::nips::nip19::{FromBech32, Nip19, Nip19Coordinate, Nip19Event, ToBech32};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// NIP-5A: Root static website manifest (replaceable per pubkey).
pub const KIND_NSITE_ROOT: u16 = 15128;
/// NIP-5A: Named static website manifest (addressable via `d` tag).
pub const KIND_NSITE_NAMED: u16 = 35128;
/// NIP-5A: Immutable versioned static website manifest.
pub const KIND_NSITE_VERSIONED: u16 = 5128;

/// NIP-5D: Root interactive napplet manifest (replaceable per pubkey).
pub const KIND_NAPPLET_ROOT: u16 = 15129;
/// NIP-5D: Named interactive napplet manifest (addressable via `d` tag).
pub const KIND_NAPPLET_NAMED: u16 = 35129;
/// NIP-5D: Immutable versioned interactive napplet manifest.
pub const KIND_NAPPLET_VERSIONED: u16 = 5129;

/// Discoverable replaceable/addressable site & napplet kinds.
pub const DISCOVERABLE_SITE_KINDS: &[u16] = &[
    KIND_NSITE_ROOT,
    KIND_NSITE_NAMED,
    KIND_NAPPLET_ROOT,
    KIND_NAPPLET_NAMED,
];

pub fn is_nsite_kind(kind: u16) -> bool {
    matches!(
        kind,
        KIND_NSITE_ROOT | KIND_NSITE_NAMED | KIND_NSITE_VERSIONED
    )
}

pub fn is_napplet_kind(kind: u16) -> bool {
    matches!(
        kind,
        KIND_NAPPLET_ROOT | KIND_NAPPLET_NAMED | KIND_NAPPLET_VERSIONED
    )
}

pub fn is_site_or_napplet_kind(kind: u16) -> bool {
    is_nsite_kind(kind) || is_napplet_kind(kind)
}

pub fn is_versioned_kind(kind: u16) -> bool {
    matches!(kind, KIND_NSITE_VERSIONED | KIND_NAPPLET_VERSIONED)
}

pub fn is_named_kind(kind: u16) -> bool {
    matches!(kind, KIND_NSITE_NAMED | KIND_NAPPLET_NAMED)
}

/// NIP-5D declared capability (`R` required or `O` optional tag).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NappletCapability {
    GetPublicKey,
    SignEvent { kind: Option<u16> },
    Nip44Encrypt,
    Nip44Decrypt,
    RelayRead,
    RelayWrite,
    ValuePayment,
    Custom(String),
}

impl NappletCapability {
    /// Parse a NIP-5D `R` or `O` tag value (e.g. `"getPublicKey"`, `"signEvent:30762"`,
    /// `"signEvent"`, `"nip44.encrypt"`, `"value"`, `"relays.write"`).
    pub fn parse(raw: &str) -> Self {
        let trimmed = raw.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower == "getpublickey" || lower == "pubkey" || lower == "identity" {
            return Self::GetPublicKey;
        }
        if lower == "signevent" || lower == "sign" {
            return Self::SignEvent { kind: None };
        }
        if let Some(rest) = lower
            .strip_prefix("signevent:")
            .or_else(|| lower.strip_prefix("sign:"))
        {
            return Self::SignEvent {
                kind: rest.trim().parse::<u16>().ok(),
            };
        }
        if lower == "nip44.encrypt" || lower == "nip44_encrypt" || lower == "encrypt" {
            return Self::Nip44Encrypt;
        }
        if lower == "nip44.decrypt" || lower == "nip44_decrypt" || lower == "decrypt" {
            return Self::Nip44Decrypt;
        }
        if lower == "relays.read" || lower == "relay.read" || lower == "read" {
            return Self::RelayRead;
        }
        if lower == "relays.write" || lower == "relay.write" || lower == "write" {
            return Self::RelayWrite;
        }
        if lower == "value" || lower == "pay" || lower == "lightning" || lower == "payment" {
            return Self::ValuePayment;
        }
        Self::Custom(trimmed.to_string())
    }

    /// Canonical wire string for `R` / `O` tags.
    pub fn as_tag_value(&self) -> String {
        match self {
            Self::GetPublicKey => "getPublicKey".to_string(),
            Self::SignEvent { kind: None } => "signEvent".to_string(),
            Self::SignEvent { kind: Some(k) } => format!("signEvent:{k}"),
            Self::Nip44Encrypt => "nip44.encrypt".to_string(),
            Self::Nip44Decrypt => "nip44.decrypt".to_string(),
            Self::RelayRead => "relays.read".to_string(),
            Self::RelayWrite => "relays.write".to_string(),
            Self::ValuePayment => "value".to_string(),
            Self::Custom(s) => s.clone(),
        }
    }

    /// Human-readable label shown on cards and in the consent modal.
    pub fn display_label(&self) -> String {
        match self {
            Self::GetPublicKey => "Read your public key".to_string(),
            Self::SignEvent { kind: None } => "Sign Nostr events".to_string(),
            Self::SignEvent { kind: Some(k) } => format!("Sign kind {k} events"),
            Self::Nip44Encrypt => "Encrypt private data (NIP-44)".to_string(),
            Self::Nip44Decrypt => "Decrypt private data (NIP-44)".to_string(),
            Self::RelayRead => "Read from your relays".to_string(),
            Self::RelayWrite => "Publish to your relays".to_string(),
            Self::ValuePayment => "Request payments (always confirms)".to_string(),
            Self::Custom(s) => format!("Capability: {s}"),
        }
    }
}

/// Strictly validated reference to a NIP-5A site or NIP-5D napplet.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NsiteTarget {
    pub kind: u16,
    /// Lowercase 64-hex author pubkey.
    pub pubkey: String,
    /// Present for named kinds (`35128`/`35129`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub d_tag: Option<String>,
    /// Present for immutable versioned kinds (`5128`/`5129`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<String>,
    /// Optional relay hints parsed from `naddr`/`nevent`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relays: Vec<String>,
    /// Normalized leading-slash initial path (defaults to `"/"`).
    #[serde(default = "default_root_path")]
    pub path: String,
}

fn default_root_path() -> String {
    "/".to_string()
}

impl NsiteTarget {
    /// Canonical address key used in URLs, Fast Pass pinning, and `EntityMap`.
    /// Format: `<kind>:<pubkey>:<d_tag_or_event_id>` (empty 3rd segment for root sites).
    pub fn address_key(&self) -> String {
        let ident = if is_versioned_kind(self.kind) {
            self.event_id.as_deref().unwrap_or("")
        } else {
            self.d_tag.as_deref().unwrap_or("")
        };
        format!("{}:{}:{}", self.kind, self.pubkey.to_ascii_lowercase(), ident)
    }

    /// Deterministic DNS-safe sandbox origin key `s-<32 hex chars>` derived from
    /// the canonical site identity (`kind:pubkey:ident`) so every site gets a
    /// distinct, strict-ASCII sandbox origin (`nsite://s-.../`, `/__nsite__/s-.../`).
    pub fn site_key(&self) -> String {
        site_key_for_address(&self.address_key())
    }

    /// Encode as NIP-19 `naddr1...` (for replaceable/addressable) or `nevent1...`
    /// (for immutable versioned `5128`/`5129`), falling back to `address_key()`.
    pub fn to_route_address(&self) -> String {
        if is_versioned_kind(self.kind)
            && let Some(ref eid_hex) = self.event_id
            && let Ok(eid) = nostr::event::EventId::from_hex(eid_hex)
        {
            let mut nev = Nip19Event::new(eid);
            if let Ok(pk) = nostr::key::PublicKey::from_hex(&self.pubkey) {
                nev = nev.author(pk);
            }
            nev = nev.kind(Kind::from(self.kind));
            if let Ok(encoded) = nev.to_bech32() {
                return encoded;
            }
        }
        if let Ok(pk) = nostr::key::PublicKey::from_hex(&self.pubkey) {
            let coord = Coordinate::new(Kind::from(self.kind), pk)
                .identifier(self.d_tag.clone().unwrap_or_default());
            let mut naddr = Nip19Coordinate::new(coord, []);
            let relay_urls: Vec<nostr::types::RelayUrl> = self
                .relays
                .iter()
                .filter_map(|r| nostr::types::RelayUrl::parse(r).ok())
                .take(4)
                .collect();
            if !relay_urls.is_empty() {
                naddr.relays = relay_urls;
            }
            if let Ok(encoded) = naddr.to_bech32() {
                return encoded;
            }
        }
        self.address_key()
    }
}

/// Derive deterministic ASCII origin key `s-<32 hex>` for any canonical `address_key`.
pub fn site_key_for_address(address_key: &str) -> String {
    let digest = hex::encode(Sha256::digest(address_key.as_bytes()));
    format!("s-{}", &digest[..32])
}

/// Validate and normalize a site file path (leading `/`, no `..`, no backslashes,
/// no NUL/control characters, no scheme prefix).
pub fn normalize_and_validate_path(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "/" {
        return Ok("/".to_string());
    }
    // Strip query string and fragment before filesystem path validation.
    let without_frag = trimmed.split('#').next().unwrap_or(trimmed);
    let path_only = without_frag.split('?').next().unwrap_or(without_frag);
    if path_only.contains('\\') || path_only.contains('\0') {
        return Err("Path contains forbidden characters".to_string());
    }
    if path_only.chars().any(|c| c.is_control()) {
        return Err("Path contains control characters".to_string());
    }
    if path_only.contains("://") {
        return Err("Path must be relative, not a full URL".to_string());
    }
    let mut segments = Vec::new();
    for seg in path_only.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." || seg.contains("..") {
            return Err("Path traversal ('..') is forbidden".to_string());
        }
        // Reject percent-encoded traversal tricks (%2e%2e / %2f / %5c).
        let lower = seg.to_ascii_lowercase();
        if lower.contains("%2e") || lower.contains("%2f") || lower.contains("%5c") || lower.contains("%00") {
            return Err("Encoded traversal characters are forbidden".to_string());
        }
        segments.push(seg);
    }
    if segments.is_empty() {
        Ok("/".to_string())
    } else {
        Ok(format!("/{}", segments.join("/")))
    }
}

/// Maximum `d`-tag length for canonical NIP-5A named sites (`50`-char base36
/// pubkey + `1..=13`-char `d` tag <= `63`-char RFC 1123 DNS label cap).
pub const MAX_NSITE_DTAG_LEN: usize = 13;

/// Maximum length of a single RFC 1123 DNS label.
pub const MAX_DNS_LABEL_LEN: usize = 63;

/// Validate a strict lowercase RFC 1123 single DNS label (`^[a-z0-9]([a-z0-9-]*[a-z0-9])?$`)
/// bounded to `1..=max_len` (where `max_len <= 63`).
///
/// Rejects dots, slashes, `@`, `:`, uppercase, whitespace, control characters,
/// leading/trailing hyphens, empty strings, and overlong labels.
pub fn is_valid_dns_label(label: &str, max_len: usize) -> bool {
    if label.is_empty() || label.len() > max_len || max_len > MAX_DNS_LABEL_LEN {
        return false;
    }
    let bytes = label.as_bytes();
    if bytes.first() == Some(&b'-') || bytes.last() == Some(&b'-') {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

/// Validate a canonical NIP-5A named-site `d` tag (`1..=13` chars, strict RFC 1123
/// lowercase DNS label so `<50-char pubkeyB36><dTag>` is always a safe single DNS label).
pub fn is_valid_nsite_d_tag(d_tag: &str) -> bool {
    is_valid_dns_label(d_tag, MAX_NSITE_DTAG_LEN)
}

/// Validate a 64-char hex SHA-256 string.
pub fn is_valid_sha256_hex(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Parse a route `:address` parameter (`naddr1...`, `nevent1...`, `npub1...`, or
/// `<kind>:<pubkey>:<d_tag_or_id>`) into an [`NsiteTarget`].
pub fn parse_address_param(raw: &str) -> Result<NsiteTarget, String> {
    let cleaned = raw
        .trim()
        .trim_start_matches("nostr:")
        .trim_end_matches('/');
    if cleaned.is_empty() {
        return Err("Empty nsite address".to_string());
    }

    // 1. NIP-19 bech32 (`naddr1`, `nevent1`, `npub1`, `nprofile1`)
    if let Ok(nip19) = Nip19::from_bech32(cleaned) {
        match nip19 {
            Nip19::Coordinate(c) => {
                let kind = c.coordinate.kind.as_u16();
                if !is_site_or_napplet_kind(kind) {
                    return Err(format!("Kind {kind} is not a NIP-5A/5D site or napplet"));
                }
                let d_tag = if c.coordinate.identifier.is_empty() {
                    None
                } else {
                    Some(c.coordinate.identifier)
                };
                return Ok(NsiteTarget {
                    kind,
                    pubkey: c.coordinate.public_key.to_hex(),
                    d_tag,
                    event_id: None,
                    relays: c.relays.into_iter().map(|r| r.to_string()).collect(),
                    path: "/".to_string(),
                });
            }
            Nip19::Event(e) => {
                let kind = match e.kind {
                    Some(k) => {
                        let raw = k.as_u16();
                        if !is_versioned_kind(raw) {
                            return Err(format!(
                                "Kind {raw} is not a NIP-5A/5D versioned nsite or napplet"
                            ));
                        }
                        raw
                    }
                    None => KIND_NSITE_VERSIONED,
                };
                let pubkey = e
                    .author
                    .map(|p| p.to_hex())
                    .unwrap_or_default();
                return Ok(NsiteTarget {
                    kind,
                    pubkey,
                    d_tag: None,
                    event_id: Some(e.event_id.to_hex()),
                    relays: e.relays.into_iter().map(|r| r.to_string()).collect(),
                    path: "/".to_string(),
                });
            }
            Nip19::Pubkey(pk) => {
                return Ok(NsiteTarget {
                    kind: KIND_NSITE_ROOT,
                    pubkey: pk.to_hex(),
                    d_tag: None,
                    event_id: None,
                    relays: Vec::new(),
                    path: "/".to_string(),
                });
            }
            Nip19::Profile(p) => {
                return Ok(NsiteTarget {
                    kind: KIND_NSITE_ROOT,
                    pubkey: p.public_key.to_hex(),
                    d_tag: None,
                    event_id: None,
                    relays: p.relays.into_iter().map(|r| r.to_string()).collect(),
                    path: "/".to_string(),
                });
            }
            _ => return Err("Unsupported NIP-19 entity for nsite".to_string()),
        }
    }

    // 2. Canonical `<kind>:<pubkey>:<d_tag_or_id>` coordinate
    let parts: Vec<&str> = cleaned.splitn(3, ':').collect();
    if parts.len() >= 2
        && let Ok(kind) = parts[0].parse::<u16>()
        && is_site_or_napplet_kind(kind)
        && is_valid_sha256_hex(parts[1])
    {
        let pubkey = parts[1].to_ascii_lowercase();
        let third = parts.get(2).copied().unwrap_or("").trim();
        let (d_tag, event_id) = if is_versioned_kind(kind) {
            (
                None,
                (!third.is_empty() && is_valid_sha256_hex(third))
                    .then(|| third.to_ascii_lowercase()),
            )
        } else {
            ((!third.is_empty()).then(|| third.to_string()), None)
        };
        return Ok(NsiteTarget {
            kind,
            pubkey,
            d_tag,
            event_id,
            relays: Vec::new(),
            path: "/".to_string(),
        });
    }

    Err(format!("Unrecognized nsite address: {cleaned}"))
}

/// Parsed NIP-5A / NIP-5D site or napplet manifest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NsiteManifest {
    pub kind: u16,
    pub event_id: String,
    pub pubkey: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub d_tag: Option<String>,
    pub created_at: u64,
    /// Validated `(normalized_path, lowercase_sha256)` pairs.
    pub paths: Vec<(String, String)>,
    /// HTTPS Blossom server hints from `server` tags.
    #[serde(default)]
    pub servers: Vec<String>,
    /// Relay hints from `relays` / `relay` tags.
    #[serde(default)]
    pub relays: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Optional NIP-5A aggregate `x` digest of sorted `<sha256> <path>\n` entries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aggregate_x: Option<String>,
    /// NIP-5D required capabilities (`R` tags).
    #[serde(default)]
    pub required_capabilities: Vec<NappletCapability>,
    /// NIP-5D optional capabilities (`O` tags).
    #[serde(default)]
    pub optional_capabilities: Vec<NappletCapability>,
    /// Lineage coordinates (`a` / `A` tags).
    #[serde(default)]
    pub parent_lineage: Vec<String>,
    /// Upstream app descriptor references (`app` tags per NIP-5A: `<kind>:<pubkey>:<d-tag>`).
    #[serde(default)]
    pub app_descriptors: Vec<String>,
    /// Topic category tags (`t`).
    #[serde(default)]
    pub tags: Vec<String>,
    /// Explicit `icon` tag or auto-detected favicon path inside `paths`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_path: Option<String>,
}

impl NsiteManifest {
    pub fn is_napplet(&self) -> bool {
        is_napplet_kind(self.kind)
    }

    pub fn is_versioned(&self) -> bool {
        is_versioned_kind(self.kind)
    }

    pub fn target(&self) -> NsiteTarget {
        NsiteTarget {
            kind: self.kind,
            pubkey: self.pubkey.clone(),
            d_tag: self.d_tag.clone(),
            event_id: if self.is_versioned() {
                Some(self.event_id.clone())
            } else {
                None
            },
            relays: self.relays.clone(),
            path: "/".to_string(),
        }
    }

    pub fn address_key(&self) -> String {
        self.target().address_key()
    }

    pub fn site_key(&self) -> String {
        self.target().site_key()
    }

    pub fn display_title(&self) -> String {
        self.title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| self.d_tag.clone())
            .unwrap_or_else(|| {
                let short = &self.pubkey[..8.min(self.pubkey.len())];
                if self.is_napplet() {
                    format!("Napplet ({short}…)")
                } else {
                    format!("Site ({short}…)")
                }
            })
    }

    /// Resolve the icon blob `(path, sha256)` if declared or present at conventional paths.
    pub fn icon_blob(&self) -> Option<(&str, &str)> {
        if let Some(ref explicit) = self.icon_path
            && let Some((p, h)) = self.find_exact_path(explicit)
        {
            return Some((p, h));
        }
        const CONVENTIONAL: &[&str] = &[
            "/favicon.svg",
            "/icon.svg",
            "/favicon.png",
            "/icon.png",
            "/apple-touch-icon.png",
            "/favicon-32x32.png",
            "/favicon.ico",
            "/logo.svg",
            "/logo.png",
        ];
        for candidate in CONVENTIONAL {
            if let Some((p, h)) = self.find_exact_path(candidate) {
                return Some((p, h));
            }
        }
        None
    }

    /// Exact case-sensitive (with case-insensitive fallback) lookup for a normalized path.
    pub fn find_exact_path(&self, normalized: &str) -> Option<(&str, &str)> {
        self.paths
            .iter()
            .find(|(p, _)| p == normalized)
            .or_else(|| {
                self.paths
                    .iter()
                    .find(|(p, _)| p.eq_ignore_ascii_case(normalized))
            })
            .map(|(p, h)| (p.as_str(), h.as_str()))
    }

    /// Resolve a requested path per NIP-5A serving rules:
    /// 1. Exact path match
    /// 2. `<path>/index.html` (directory index)
    /// 3. `/index.html` (SPA fallback for extensionless routes)
    /// 4. `/404.html`
    pub fn resolve_path(&self, raw_path: &str) -> Result<Option<(&str, &str, bool)>, String> {
        let normalized = normalize_and_validate_path(raw_path)?;
        if normalized != "/"
            && let Some((p, h)) = self.find_exact_path(&normalized)
        {
            return Ok(Some((p, h, false)));
        }
        let dir_index = if normalized == "/" {
            "/index.html".to_string()
        } else {
            format!("{}/index.html", normalized.trim_end_matches('/'))
        };
        if let Some((p, h)) = self.find_exact_path(&dir_index) {
            return Ok(Some((p, h, false)));
        }
        // Only SPA-fallback extensionless routes (don't serve index.html for missing .js/.png).
        let last_seg = normalized.rsplit('/').next().unwrap_or("");
        if !last_seg.contains('.')
            && let Some((p, h)) = self.find_exact_path("/index.html")
        {
            return Ok(Some((p, h, false)));
        }
        if let Some((p, h)) = self.find_exact_path("/404.html") {
            return Ok(Some((p, h, true)));
        }
        Ok(None)
    }

    /// Compute the deterministic aggregate SHA-256 digest over sorted `(path, hash)` pairs.
    pub fn compute_aggregate_hash(&self) -> String {
        compute_paths_aggregate_hash(&self.paths)
    }

    /// Verify optional `x` aggregate hash tag (returns `true` if absent or matches).
    pub fn verify_aggregate_hash(&self) -> bool {
        match self.aggregate_x.as_deref() {
            Some(declared) if is_valid_sha256_hex(declared) => {
                declared.eq_ignore_ascii_case(&self.compute_aggregate_hash())
            }
            Some(_) => false,
            None => true,
        }
    }
}

/// Deterministic NIP-5A aggregate SHA-256 over lexicographically sorted
/// `<sha256> <absolute-path>\n` lines (strictly per `assets/docs/nips/nip_5A.md`).
pub fn compute_paths_aggregate_hash(paths: &[(String, String)]) -> String {
    let mut deduped = BTreeMap::new();
    for (p, h) in paths {
        if let Ok(norm) = normalize_and_validate_path(p)
            && is_valid_sha256_hex(h)
        {
            deduped.insert(norm, h.to_ascii_lowercase());
        }
    }
    let mut lines: Vec<String> = deduped
        .into_iter()
        .map(|(path, hash)| format!("{hash} {path}\n"))
        .collect();
    lines.sort();
    let mut hasher = Sha256::new();
    for line in lines {
        hasher.update(line.as_bytes());
    }
    hex::encode(hasher.finalize())
}

/// Parse a Nostr event into an [`NsiteManifest`] (validating all paths and hashes).
pub fn parse_manifest_event(event: &Event) -> Option<NsiteManifest> {
    let kind = event.kind.as_u16();
    if !is_site_or_napplet_kind(kind) {
        return None;
    }

    let mut d_tag = None;
    let mut d_tag_seen = false;
    let mut paths = Vec::new();
    let mut servers = Vec::new();
    let mut relays = Vec::new();
    let mut title = None;
    let mut description = None;
    let mut source = None;
    let mut aggregate_x = None;
    let mut required_capabilities = Vec::new();
    let mut optional_capabilities = Vec::new();
    let mut parent_lineage = Vec::new();
    let mut app_descriptors = Vec::new();
    let mut tags = Vec::new();
    let mut icon_path = None;

    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        let Some(tag_name) = slice.first().map(String::as_str) else {
            continue;
        };
        match tag_name {
            "d" => {
                if !d_tag_seen && is_named_kind(kind) {
                    d_tag_seen = true;
                    if let Some(raw) = slice.get(1) {
                        let valid = if kind == KIND_NSITE_NAMED {
                            is_valid_nsite_d_tag(raw)
                        } else {
                            is_valid_dns_label(raw, MAX_DNS_LABEL_LEN)
                        };
                        if valid {
                            d_tag = Some(raw.to_string());
                        }
                    }
                }
            }
            "path" => {
                if let (Some(raw_path), Some(raw_hash)) = (slice.get(1), slice.get(2))
                    && let Ok(norm_path) = normalize_and_validate_path(raw_path)
                    && is_valid_sha256_hex(raw_hash.trim())
                {
                    let hash = raw_hash.trim().to_ascii_lowercase();
                    if let Some(existing) = paths.iter_mut().find(|(p, _)| *p == norm_path) {
                        existing.1 = hash;
                    } else {
                        paths.push((norm_path, hash));
                    }
                }
            }
            "server" => {
                if let Some(raw_srv) = slice.get(1).map(|s| s.trim())
                    && let Ok(u) = url::Url::parse(raw_srv)
                    && u.scheme().eq_ignore_ascii_case("https")
                {
                    let norm = raw_srv.trim_end_matches('/').to_string();
                    if !servers.iter().any(|s: &String| s.eq_ignore_ascii_case(&norm)) {
                        servers.push(norm);
                    }
                }
            }
            "relays" => {
                for r in slice.iter().skip(1) {
                    if let Ok(u) = nostr::types::RelayUrl::parse(r.as_str()) {
                        let s = u.to_string();
                        if !relays.contains(&s) {
                            relays.push(s);
                        }
                    }
                }
            }
            "relay" => {
                if let Some(r) = slice.get(1)
                    && let Ok(u) = nostr::types::RelayUrl::parse(r.as_str())
                {
                    let s = u.to_string();
                    if !relays.contains(&s) {
                        relays.push(s);
                    }
                }
            }
            "title" => {
                if let Some(v) = slice.get(1).map(|s| s.trim()).filter(|s| !s.is_empty()) {
                    title = Some(v.to_string());
                }
            }
            "description" | "summary" => {
                if description.is_none()
                    && let Some(v) = slice.get(1).map(|s| s.trim()).filter(|s| !s.is_empty())
                {
                    description = Some(v.to_string());
                }
            }
            "source" => {
                if let Some(v) = slice.get(1).map(|s| s.trim()).filter(|s| !s.is_empty()) {
                    source = Some(v.to_string());
                }
            }
            "x" => {
                // NIP-5A canonical format: ["x", "<sha256-hex>", "aggregate"].
                // Ignore unrelated `x` tags that carry a different marker, but
                // fail closed on any malformed, missing, empty, or conflicting
                // aggregate (or unmarked) `x` tag so tampered manifests can
                // never silently bypass aggregate hash verification.
                let marker_ok = slice
                    .get(2)
                    .map(|m| m.trim().eq_ignore_ascii_case("aggregate"))
                    .unwrap_or(true);
                if marker_ok {
                    let v = slice.get(1).map(|s| s.trim())?;
                    if !is_valid_sha256_hex(v) {
                        return None;
                    }
                    let lower = v.to_ascii_lowercase();
                    if let Some(existing) = aggregate_x.as_deref()
                        && existing != lower
                    {
                        return None;
                    }
                    aggregate_x = Some(lower);
                }
            }
            "R" => {
                for raw_cap in slice.iter().skip(1) {
                    if !raw_cap.trim().is_empty() {
                        let cap = NappletCapability::parse(raw_cap);
                        if !required_capabilities.contains(&cap) {
                            required_capabilities.push(cap);
                        }
                    }
                }
            }
            "O" => {
                for raw_cap in slice.iter().skip(1) {
                    if !raw_cap.trim().is_empty() {
                        let cap = NappletCapability::parse(raw_cap);
                        if !optional_capabilities.contains(&cap) {
                            optional_capabilities.push(cap);
                        }
                    }
                }
            }
            "a" | "A" => {
                if let Some(v) = slice.get(1).map(|s| s.trim()).filter(|s| !s.is_empty()) {
                    parent_lineage.push(v.to_string());
                }
            }
            "app" => {
                if let Some(v) = slice.get(1).map(|s| s.trim()).filter(|s| !s.is_empty()) {
                    let s = v.to_string();
                    if !app_descriptors.contains(&s) {
                        app_descriptors.push(s);
                    }
                }
            }
            "t" => {
                if let Some(v) = slice.get(1).map(|s| s.trim()).filter(|s| !s.is_empty()) {
                    let lower = v.to_ascii_lowercase();
                    if !tags.contains(&lower) {
                        tags.push(lower);
                    }
                }
            }
            "icon" => {
                if let Some(v) = slice.get(1).map(|s| s.trim())
                    && let Ok(norm) = normalize_and_validate_path(v)
                {
                    icon_path = Some(norm);
                }
            }
            _ => {}
        }
    }

    if is_named_kind(kind) && d_tag.is_none() {
        return None;
    }

    Some(NsiteManifest {
        kind,
        event_id: event.id.to_hex(),
        pubkey: event.pubkey.to_hex(),
        d_tag,
        created_at: event.created_at.as_secs(),
        paths,
        servers,
        relays,
        title,
        description,
        source,
        aggregate_x,
        required_capabilities,
        optional_capabilities,
        parent_lineage,
        app_descriptors,
        tags,
        icon_path,
    })
}

/// Build tags for publishing a NIP-5A or NIP-5D manifest event.
#[allow(clippy::too_many_arguments)]
pub fn build_nsite_manifest_tags(
    kind: u16,
    d_tag: Option<&str>,
    paths: &[(String, String)],
    servers: &[String],
    title: Option<&str>,
    description: Option<&str>,
    source: Option<&str>,
    relays: &[String],
    required_capabilities: &[NappletCapability],
    optional_capabilities: &[NappletCapability],
    topic_tags: &[String],
) -> Vec<Tag> {
    let mut tags = Vec::new();
    if is_named_kind(kind)
        && let Some(d) = d_tag.map(str::trim).filter(|s| !s.is_empty())
    {
        let valid = if kind == KIND_NSITE_NAMED {
            is_valid_nsite_d_tag(d)
        } else {
            is_valid_dns_label(d, MAX_DNS_LABEL_LEN)
        };
        if valid {
            tags.push(Tag::identifier(d.to_string()));
        }
    }
    let mut validated_paths = Vec::new();
    for (p, h) in paths {
        if let Ok(norm) = normalize_and_validate_path(p)
            && is_valid_sha256_hex(h)
        {
            let lh = h.to_ascii_lowercase();
            tags.push(Tag::custom("path", vec![norm.clone(), lh.clone()]));
            validated_paths.push((norm, lh));
        }
    }
    if !validated_paths.is_empty() {
        let agg = compute_paths_aggregate_hash(&validated_paths);
        tags.push(Tag::custom("x", vec![agg, "aggregate".to_string()]));
    }
    for srv in servers {
        let trimmed = srv.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            tags.push(Tag::custom("server", vec![trimmed.to_string()]));
        }
    }
    if let Some(t) = title.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("title", vec![t.to_string()]));
    }
    if let Some(d) = description.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("description", vec![d.to_string()]));
    }
    if let Some(s) = source.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("source", vec![s.to_string()]));
    }
    if !relays.is_empty() {
        tags.push(Tag::custom("relays", relays.to_vec()));
    }
    for cap in required_capabilities {
        tags.push(Tag::custom("R", vec![cap.as_tag_value()]));
    }
    for cap in optional_capabilities {
        tags.push(Tag::custom("O", vec![cap.as_tag_value()]));
    }
    for t in topic_tags {
        let trimmed = t.trim().trim_start_matches('#').to_ascii_lowercase();
        if !trimmed.is_empty() {
            tags.push(Tag::custom("t", vec![trimmed]));
        }
    }
    let alt = if is_napplet_kind(kind) {
        "Interactive Nostr applet manifest (NIP-5D)"
    } else {
        "Static website manifest (NIP-5A)"
    };
    tags.push(Tag::custom("alt", vec![alt.to_string()]));
    tags
}

/// Content-Type for serving a file inside an nsite sandbox.
pub fn content_type_for_site_path(path: &str) -> &'static str {
    let lower = path.to_ascii_lowercase();
    let ext = lower.rsplit('.').next().unwrap_or("");
    match ext {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" | "cjs" => "application/javascript; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "webmanifest" => "application/manifest+json; charset=utf-8",
        "txt" => "text/plain; charset=utf-8",
        "md" => "text/markdown; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "xml" => "application/xml; charset=utf-8",
        "wasm" => "application/wasm",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "ogg" => "audio/ogg",
        "wav" => "audio/wav",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent};
    use nostr::key::Keys;

    #[test]
    fn rejects_path_traversal_and_normalizes_clean_paths() {
        assert_eq!(normalize_and_validate_path("").unwrap(), "/");
        assert_eq!(normalize_and_validate_path("index.html").unwrap(), "/index.html");
        assert_eq!(normalize_and_validate_path("//assets/./app.js?v=1#top").unwrap(), "/assets/app.js");
        assert!(normalize_and_validate_path("../etc/passwd").is_err());
        assert!(normalize_and_validate_path("/assets/../../secret").is_err());
        assert!(normalize_and_validate_path("/foo%2e%2e/bar").is_err());
        assert!(normalize_and_validate_path("C:\\windows\\win.ini").is_err());
        assert!(normalize_and_validate_path("https://evil.example/x").is_err());
    }

    #[test]
    fn resolves_spa_routes_and_rejects_missing_assets() {
        let h_index = "11".repeat(32);
        let h_js = "22".repeat(32);
        let h_404 = "33".repeat(32);
        let manifest = NsiteManifest {
            kind: KIND_NAPPLET_NAMED,
            event_id: "aa".repeat(32),
            pubkey: "bb".repeat(32),
            d_tag: Some("tetris".to_string()),
            created_at: 1,
            paths: vec![
                ("/index.html".to_string(), h_index.clone()),
                ("/app.js".to_string(), h_js.clone()),
                ("/404.html".to_string(), h_404.clone()),
            ],
            servers: vec![],
            relays: vec![],
            title: Some("Tetris".to_string()),
            description: None,
            source: None,
            aggregate_x: None,
            required_capabilities: vec![],
            optional_capabilities: vec![],
            parent_lineage: vec![],
            app_descriptors: vec![],
            tags: vec![],
            icon_path: None,
        };

        assert_eq!(
            manifest.resolve_path("/").unwrap(),
            Some(("/index.html", h_index.as_str(), false))
        );
        assert_eq!(
            manifest.resolve_path("/app.js").unwrap(),
            Some(("/app.js", h_js.as_str(), false))
        );
        // Extensionless SPA route resolves to /index.html
        assert_eq!(
            manifest.resolve_path("/scores/weekly").unwrap(),
            Some(("/index.html", h_index.as_str(), false))
        );
        // Missing asset with extension falls back to 404.html (marked is_404 = true)
        assert_eq!(
            manifest.resolve_path("/missing.js").unwrap(),
            Some(("/404.html", h_404.as_str(), true))
        );
    }

    #[test]
    fn parses_napplet_manifest_and_verifies_aggregate_hash() {
        let keys = Keys::generate();
        let h_index = "ab".repeat(32);
        let h_icon = "cd".repeat(32);
        let tags = build_nsite_manifest_tags(
            KIND_NAPPLET_NAMED,
            Some("arcade"),
            &[
                ("/index.html".to_string(), h_index.clone()),
                ("/favicon.png".to_string(), h_icon.clone()),
            ],
            &["https://media.example.com".to_string()],
            Some("Arcade Box"),
            Some("Play Nostr mini-games"),
            None,
            &["wss://relay.example.com".to_string()],
            &[
                NappletCapability::GetPublicKey,
                NappletCapability::SignEvent { kind: Some(30762) },
            ],
            &[NappletCapability::ValuePayment],
            &["gaming".to_string()],
        );
        let ev = EventBuilder::new(Kind::from(KIND_NAPPLET_NAMED), "")
            .tags(tags)
            .finalize(&keys)
            .unwrap();
        let parsed = parse_manifest_event(&ev).expect("valid napplet manifest");
        assert!(parsed.is_napplet());
        assert_eq!(parsed.d_tag.as_deref(), Some("arcade"));
        assert!(parsed.verify_aggregate_hash());
        // Verify emitted `x` tag strictly includes the NIP-5A "aggregate" marker.
        assert!(ev.tags.iter().any(|t| {
            let s = t.as_slice();
            s.first().map(String::as_str) == Some("x")
                && s.get(1).map(String::as_str) == parsed.aggregate_x.as_deref()
                && s.get(2).map(String::as_str) == Some("aggregate")
        }));
        assert_eq!(parsed.icon_blob(), Some(("/favicon.png", h_icon.as_str())));
        assert_eq!(parsed.required_capabilities.len(), 2);
        assert_eq!(parsed.optional_capabilities, vec![NappletCapability::ValuePayment]);

        // Round-trip via route address (`naddr1...`)
        let route_addr = parsed.target().to_route_address();
        assert!(route_addr.starts_with("naddr1"));
        let decoded = parse_address_param(&route_addr).unwrap();
        assert_eq!(decoded.address_key(), parsed.address_key());
        assert_eq!(decoded.site_key(), parsed.site_key());
    }

    #[test]
    fn aggregate_hash_matches_nip5a_spec_vector_and_separates_app_descriptors() {
        // Exact spec example from `assets/docs/nips/nip_5A.md:87-102`:
        // lines sorted lexicographically as `<sha256> <path>\n`.
        let h1 = "186ea5fd14e88fd1ac49351759e7ab906fa94892002b60bf7f5a428f28ca1c99";
        let h2 = "fedcba0987654321fedcba0987654321fedcba0987654321fedcba0987654321";
        let expected_input = format!("{h1} /index.html\n{h2} /favicon.ico\n");
        let expected_hash = hex::encode(Sha256::digest(expected_input.as_bytes()));

        // Reverse input order — hash must be identical and sorted by `<hash> <path>\n`
        // (note `/favicon.ico` sorts before `/index.html` by path, but `186e...` sorts
        // before `fedc...` by hash, proving `<sha256> <path>\n` sorting!).
        let computed = compute_paths_aggregate_hash(&[
            ("/favicon.ico".to_string(), h2.to_string()),
            ("/index.html".to_string(), h1.to_string()),
        ]);
        assert_eq!(computed, expected_hash);

        let keys = Keys::generate();
        let ev = EventBuilder::new(Kind::from(KIND_NSITE_ROOT), "")
            .tag(Tag::custom("path", ["/favicon.ico", h2]))
            .tag(Tag::custom("path", ["/index.html", h1]))
            .tag(Tag::custom("x", [expected_hash.as_str(), "aggregate"]))
            .tag(Tag::custom(
                "app",
                ["31990:1111111111111111111111111111111111111111111111111111111111111111:demo", "wss://relay.example"],
            ))
            .tag(Tag::custom("t", ["Docs"]))
            .finalize(&keys)
            .unwrap();
        let parsed = parse_manifest_event(&ev).expect("spec-compliant manifest");
        assert!(parsed.verify_aggregate_hash());
        assert_eq!(
            parsed.app_descriptors,
            vec!["31990:1111111111111111111111111111111111111111111111111111111111111111:demo"]
        );
        assert_eq!(parsed.tags, vec!["docs"]);
    }

    #[test]
    fn named_site_rejects_malicious_or_non_rfc1123_d_tags() {
        let keys = Keys::generate();
        let h = "11".repeat(32);

        for bad_d in [
            "",
            " ",
            "@evil.com#",
            "evil.com",
            "a/b",
            "foo:8080",
            "UPPER",
            "MixedCase",
            "-leading",
            "trailing-",
            "bad\nline",
            "bad\0nul",
            "under_score",
            "fourteen-chars", // > 13 chars for kind 35128
            &"a".repeat(64),
        ] {
            assert!(!is_valid_nsite_d_tag(bad_d), "should reject d_tag={bad_d:?}");
            let ev = EventBuilder::new(Kind::from(KIND_NSITE_NAMED), "")
                .tag(Tag::identifier(bad_d))
                .tag(Tag::custom("path", ["/index.html", h.as_str()]))
                .finalize(&keys)
                .unwrap();
            assert!(
                parse_manifest_event(&ev).is_none(),
                "kind 35128 with invalid d_tag={bad_d:?} must be rejected"
            );
        }

        // Valid NIP-5A named site d_tags pass (1..=13 chars, lowercase alphanumeric/hyphen).
        for good_d in ["a", "blog", "my-site-1", "a234567890123"] {
            assert!(is_valid_nsite_d_tag(good_d), "should accept d_tag={good_d:?}");
            let ev = EventBuilder::new(Kind::from(KIND_NSITE_NAMED), "")
                .tag(Tag::identifier(good_d))
                .tag(Tag::custom("path", ["/index.html", h.as_str()]))
                .finalize(&keys)
                .unwrap();
            let parsed = parse_manifest_event(&ev).expect("valid kind 35128 manifest");
            assert_eq!(parsed.d_tag.as_deref(), Some(good_d));
        }

        // Missing d tag on kind 35128 is rejected.
        let missing_d = EventBuilder::new(Kind::from(KIND_NSITE_NAMED), "")
            .tag(Tag::custom("path", ["/index.html", h.as_str()]))
            .finalize(&keys)
            .unwrap();
        assert!(parse_manifest_event(&missing_d).is_none());

        // Kind 35129 napplets allow RFC 1123 single DNS labels up to 63 chars, reject >63 or hostile.
        assert!(is_valid_dns_label(&"a".repeat(63), MAX_DNS_LABEL_LEN));
        assert!(!is_valid_dns_label(&"a".repeat(64), MAX_DNS_LABEL_LEN));
    }

    #[test]
    fn malformed_or_conflicting_aggregate_x_tags_fail_closed() {
        let keys = Keys::generate();
        let h_index = "11".repeat(32);
        let valid_agg = compute_paths_aggregate_hash(&[("/index.html".to_string(), h_index.clone())]);
        let other_valid_hex = "22".repeat(32);
        assert_ne!(valid_agg, other_valid_hex);

        // 1. Corrupted aggregate `x` tag -> rejected.
        let ev_corrupted = EventBuilder::new(Kind::from(KIND_NSITE_ROOT), "")
            .tag(Tag::custom("path", ["/index.html", h_index.as_str()]))
            .tag(Tag::custom("x", ["corrupted", "aggregate"]))
            .finalize(&keys)
            .unwrap();
        assert!(
            parse_manifest_event(&ev_corrupted).is_none(),
            "corrupted aggregate x tag must fail closed"
        );

        // 2. Empty aggregate `x` tag -> rejected.
        let ev_empty = EventBuilder::new(Kind::from(KIND_NSITE_ROOT), "")
            .tag(Tag::custom("path", ["/index.html", h_index.as_str()]))
            .tag(Tag::custom("x", ["", "aggregate"]))
            .finalize(&keys)
            .unwrap();
        assert!(
            parse_manifest_event(&ev_empty).is_none(),
            "empty aggregate x tag must fail closed"
        );

        // 3. Truncated / unmarked `x` tag -> rejected.
        let ev_short = EventBuilder::new(Kind::from(KIND_NSITE_ROOT), "")
            .tag(Tag::custom("path", ["/index.html", h_index.as_str()]))
            .tag(Tag::custom("x", ["short"]))
            .finalize(&keys)
            .unwrap();
        assert!(
            parse_manifest_event(&ev_short).is_none(),
            "short unmarked x tag must fail closed"
        );

        // 4. Bare `["x"]` tag without value -> rejected.
        let ev_bare = EventBuilder::new(Kind::from(KIND_NSITE_ROOT), "")
            .tag(Tag::custom("path", ["/index.html", h_index.as_str()]))
            .tag(Tag::custom("x", Vec::<String>::new()))
            .finalize(&keys)
            .unwrap();
        assert!(
            parse_manifest_event(&ev_bare).is_none(),
            "bare x tag without hash value must fail closed"
        );

        // 5. Conflicting duplicate aggregate `x` tags -> rejected.
        let ev_conflict = EventBuilder::new(Kind::from(KIND_NSITE_ROOT), "")
            .tag(Tag::custom("path", ["/index.html", h_index.as_str()]))
            .tag(Tag::custom("x", [other_valid_hex.as_str(), "aggregate"]))
            .tag(Tag::custom("x", [valid_agg.as_str(), "aggregate"]))
            .finalize(&keys)
            .unwrap();
        assert!(
            parse_manifest_event(&ev_conflict).is_none(),
            "conflicting duplicate aggregate x tags must fail closed"
        );

        // 6. Identical duplicate aggregate `x` tags (case-insensitive) -> accepted & verified.
        let ev_dup_same = EventBuilder::new(Kind::from(KIND_NSITE_ROOT), "")
            .tag(Tag::custom("path", ["/index.html", h_index.as_str()]))
            .tag(Tag::custom("x", [valid_agg.as_str(), "aggregate"]))
            .tag(Tag::custom("x", [valid_agg.to_ascii_uppercase().as_str(), "aggregate"]))
            .finalize(&keys)
            .unwrap();
        let parsed_same = parse_manifest_event(&ev_dup_same).expect("identical duplicates allowed");
        assert!(parsed_same.verify_aggregate_hash());

        // 7. Unrelated `x` tag with a non-aggregate marker is ignored.
        let ev_other_marker = EventBuilder::new(Kind::from(KIND_NSITE_ROOT), "")
            .tag(Tag::custom("path", ["/index.html", h_index.as_str()]))
            .tag(Tag::custom("x", ["not-a-sha256", "other-marker"]))
            .tag(Tag::custom("x", [valid_agg.as_str(), "aggregate"]))
            .finalize(&keys)
            .unwrap();
        let parsed_other =
            parse_manifest_event(&ev_other_marker).expect("unrelated marker should be ignored");
        assert!(parsed_other.verify_aggregate_hash());

        // 8. Valid-hex mismatched aggregate hash fails `verify_aggregate_hash()`.
        let ev_mismatch = EventBuilder::new(Kind::from(KIND_NSITE_ROOT), "")
            .tag(Tag::custom("path", ["/index.html", h_index.as_str()]))
            .tag(Tag::custom("x", [other_valid_hex.as_str(), "aggregate"]))
            .finalize(&keys)
            .unwrap();
        let parsed_mismatch = parse_manifest_event(&ev_mismatch).expect("valid hex parses");
        assert!(!parsed_mismatch.verify_aggregate_hash());
    }

    #[test]
    fn p3_02_parse_address_param_validates_nevent_versioned_kind() {
        use nostr::event::EventId;

        let ev_id = EventId::from_byte_array([0x44; 32]);

        // 1. Omitted kind defaults to KIND_NSITE_VERSIONED (5128).
        let nevent_default = Nip19Event::new(ev_id).to_bech32().unwrap();
        let target_default = parse_address_param(&nevent_default).expect("default kind allowed");
        assert_eq!(target_default.kind, KIND_NSITE_VERSIONED);

        // 2. Explicit versioned site (5128) and versioned napplet (5129) succeed.
        for valid_kind in [KIND_NSITE_VERSIONED, KIND_NAPPLET_VERSIONED] {
            let mut ne = Nip19Event::new(ev_id);
            ne.kind = Some(Kind::Custom(valid_kind));
            let encoded = ne.to_bech32().unwrap();
            let target = parse_address_param(&encoded).expect("versioned kind allowed");
            assert_eq!(target.kind, valid_kind);
        }

        // 3. Arbitrary kinds (kind:1) and non-versioned replaceable/named site kinds (15128, 35128) fail closed.
        for invalid_kind in [1u16, KIND_NSITE_ROOT, KIND_NSITE_NAMED, KIND_NAPPLET_ROOT, KIND_NAPPLET_NAMED] {
            let mut ne = Nip19Event::new(ev_id);
            ne.kind = Some(Kind::from(invalid_kind));
            let encoded = ne.to_bech32().unwrap();
            assert!(
                parse_address_param(&encoded).is_err(),
                "nevent with non-versioned kind {invalid_kind} must be rejected"
            );
        }
    }
}
