//! Nostr Attestations & Trusted Lists protocol layer.
//!
//! Pure, runtime-free parsers, builders, validity evaluation, dual-read/dual-write
//! conflict resolution, and assertion payload summarization for:
//! - Kind `31871`: Attestation (addressable)
//! - Kind `31872`: Attestation Request (addressable)
//! - Kind `31873`: Legacy Attestor Recommendation (addressable)
//! - Kind `31874`: Legacy Trusted Attestors list (addressable)
//! - Kind `11871`: Legacy Attestor Proficiency Declaration (replaceable)
//! - Kinds `30392..=30395`: Trusted Lists (`t=trusted-attestor`, `t=trusted-attestors`,
//!   `t=k:<kind>`, `t=subject:<hex>`, migration aliases `t=attestor-recommendation`,
//!   `t=attestor-proficiency`)
//! - Kind `1040`: NIP-03 OpenTimestamps attestation anchor awareness

use nostr::event::{Event, EventBuilder, Kind, Tag};
use nostr::key::PublicKey;
use std::collections::{BTreeSet, HashMap};

pub const KIND_ATTESTATION: u16 = 31871;
pub const KIND_ATTESTATION_REQUEST: u16 = 31872;
pub const KIND_ATTESTOR_RECOMMENDATION: u16 = 31873;
pub const KIND_TRUSTED_ATTESTORS_LEGACY: u16 = 31874;
pub const KIND_ATTESTOR_PROFICIENCY: u16 = 11871;
pub const KIND_TRUSTED_LIST_MIN: u16 = 30392;
pub const KIND_TRUSTED_LIST_MAX: u16 = 30395;
pub const KIND_OTS_ATTESTATION: u16 = 1040;

pub const TL_TAG_TRUSTED_ATTESTORS: &str = "trusted-attestors";
pub const TL_TAG_TRUSTED_ATTESTOR: &str = "trusted-attestor";
pub const TL_ALIAS_RECOMMENDATION: &str = "attestor-recommendation";
pub const TL_ALIAS_PROFICIENCY: &str = "attestor-proficiency";
pub const TL_TAG_KIND_PREFIX: &str = "k:";
pub const TL_TAG_SUBJECT_PREFIX: &str = "subject:";

/// Lifecycle status declared on a kind-`31871` attestation (`s` tag).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AttestationStatus {
    Verifying,
    Valid,
    Invalid,
    Revoked,
}

impl AttestationStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Verifying => "verifying",
            Self::Valid => "valid",
            Self::Invalid => "invalid",
            Self::Revoked => "revoked",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "verifying" => Some(Self::Verifying),
            "valid" => Some(Self::Valid),
            "invalid" => Some(Self::Invalid),
            "revoked" => Some(Self::Revoked),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Verifying => "Verifying",
            Self::Valid => "Valid",
            Self::Invalid => "Invalid",
            Self::Revoked => "Revoked",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Verifying => "Assessment in progress; evidence is still being reviewed.",
            Self::Valid => "Assertion is confirmed as accurate for the validity window.",
            Self::Invalid => "Assertion is not supported by available evidence.",
            Self::Revoked => "Previous attestation is withdrawn and should no longer be trusted.",
        }
    }
}

/// Time-evaluated effective validity of a kind-`31871` attestation at `now_secs`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EffectiveValidity {
    Verifying,
    Valid,
    NotYetValid { valid_from: u64 },
    Expired { valid_to: u64 },
    Invalid,
    Revoked,
    Unknown,
}

impl EffectiveValidity {
    pub fn label(self) -> &'static str {
        match self {
            Self::Verifying => "Verifying",
            Self::Valid => "Valid",
            Self::NotYetValid { .. } => "Scheduled",
            Self::Expired { .. } => "Expired",
            Self::Invalid => "Invalid",
            Self::Revoked => "Revoked",
            Self::Unknown => "Unknown",
        }
    }

    pub fn is_currently_valid(self) -> bool {
        matches!(self, Self::Valid)
    }
}

/// Reference to the attested target event (regular `e` tag vs addressable/replaceable `a` tag).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum AssertionRef {
    EventId(String),
    Address(String),
}

impl AssertionRef {
    /// Canonical store/cache key (`e:<64-hex>` or `a:<kind:pubkey:d>`).
    pub fn canonical_key(&self) -> String {
        match self {
            Self::EventId(id) => format!("e:{}", id.to_ascii_lowercase()),
            Self::Address(coord) => format!("a:{}", normalize_address(coord)),
        }
    }

    pub fn tag_name(&self) -> &'static str {
        match self {
            Self::EventId(_) => "e",
            Self::Address(_) => "a",
        }
    }

    pub fn value(&self) -> &str {
        match self {
            Self::EventId(v) | Self::Address(v) => v,
        }
    }

    /// Extract the target event kind if this is an `a` coordinate (`kind:pubkey:d`).
    pub fn address_kind(&self) -> Option<u16> {
        match self {
            Self::Address(coord) => coord.split(':').next()?.parse::<u16>().ok(),
            Self::EventId(_) => None,
        }
    }

    /// Parse an `a` coordinate (`kind:pubkey:d`) into `(kind, pubkey_hex, d_tag)`.
    pub fn parse_address(&self) -> Option<(u16, String, String)> {
        match self {
            Self::Address(coord) => {
                let mut parts = coord.splitn(3, ':');
                let kind = parts.next()?.trim().parse::<u16>().ok()?;
                let pk = parts.next()?.trim().to_ascii_lowercase();
                let d = parts.next()?.to_string();
                if pk.len() == 64 && pk.bytes().all(|b| b.is_ascii_hexdigit()) {
                    Some((kind, pk, d))
                } else {
                    None
                }
            }
            Self::EventId(_) => None,
        }
    }
}

fn normalize_address(coord: &str) -> String {
    let mut parts = coord.splitn(3, ':');
    let kind = parts.next().unwrap_or("").trim();
    let pk = parts.next().unwrap_or("").trim().to_ascii_lowercase();
    let d = parts.next().unwrap_or("");
    format!("{kind}:{pk}:{d}")
}

/// Choose the spec-compliant [`AssertionRef`] for any Nostr event:
/// - Addressable (`30000..=39999`) → `a` (`kind:pubkey:d`)
/// - Replaceable (`0`, `3`, `10000..=19999`) → `a` (`kind:pubkey:`)
/// - Regular / ephemeral → `e` (`event_id_hex`)
pub fn assertion_ref_for_event(event: &Event) -> AssertionRef {
    let k = event.kind.as_u16();
    if event.kind.is_addressable() {
        let d = get_tag_value(event, "d").unwrap_or_default();
        AssertionRef::Address(format!("{k}:{}:{d}", event.pubkey.to_hex()))
    } else if event.kind.is_replaceable() {
        AssertionRef::Address(format!("{k}:{}:", event.pubkey.to_hex()))
    } else {
        AssertionRef::EventId(event.id.to_hex())
    }
}

/// Parsed kind-`31871` Attestation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedAttestation {
    pub event_id: String,
    pub attestor_pubkey: String,
    pub created_at: u64,
    pub d_tag: String,
    /// `None` only when an explicit `s` tag carried an unrecognized/malformed value.
    /// When the `s` tag is omitted entirely, defaults to `Some(AttestationStatus::Valid)`.
    pub status: Option<AttestationStatus>,
    /// Target assertion reference. May be `None` only on incoming `s=revoked`
    /// events for compatibility with revocation examples that omit `e`/`a`.
    pub assertion_ref: Option<AssertionRef>,
    pub relay_hint: Option<String>,
    pub valid_from: Option<u64>,
    pub valid_to: Option<u64>,
    pub expiration: Option<u64>,
    /// Optional reference to the kind-`31872` request coordinate/event ID (`request` tag).
    pub request_ref: Option<String>,
    pub content: String,
}

impl ParsedAttestation {
    /// Evaluate effective validity at `now_secs`.
    ///
    /// Spec rules:
    /// - Missing `valid_from` defaults to `assertion_created_at` (or attestation `created_at` if unknown).
    /// - Missing `valid_to` means perpetual validity (unless NIP-40 `expiration` has passed).
    pub fn effective_validity(
        &self,
        now_secs: u64,
        assertion_created_at: Option<u64>,
    ) -> EffectiveValidity {
        let Some(status) = self.status else {
            return EffectiveValidity::Unknown;
        };
        match status {
            AttestationStatus::Verifying => EffectiveValidity::Verifying,
            AttestationStatus::Invalid => EffectiveValidity::Invalid,
            AttestationStatus::Revoked => EffectiveValidity::Revoked,
            AttestationStatus::Valid => {
                let effective_from = self
                    .valid_from
                    .or(assertion_created_at)
                    .unwrap_or(self.created_at);
                if now_secs < effective_from {
                    return EffectiveValidity::NotYetValid {
                        valid_from: effective_from,
                    };
                }
                let effective_end = match (self.valid_to, self.expiration) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (Some(a), None) => Some(a),
                    (None, Some(b)) => Some(b),
                    (None, None) => None,
                };
                if let Some(end) = effective_end
                    && now_secs > end
                {
                    return EffectiveValidity::Expired { valid_to: end };
                }
                EffectiveValidity::Valid
            }
        }
    }
}

/// Parsed kind-`31872` Attestation Request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedAttestationRequest {
    pub event_id: String,
    pub requester_pubkey: String,
    pub created_at: u64,
    pub d_tag: String,
    pub assertion_ref: AssertionRef,
    pub relay_hint: Option<String>,
    /// Optional requested attestors (`p` tags, normalized 64-char hex).
    pub requested_attestors: Vec<String>,
    /// Optional Cashu bounty token string (`cashu_token` tag — never auto-redeemed).
    pub cashu_token: Option<String>,
    pub content: String,
}

/// Parsed singular trust / proficiency edge (modern `30392` `t=trusted-attestor`
/// or legacy `31873` recommendation / `11871` proficiency).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedTrustedAttestor {
    pub event_id: String,
    pub kind: u16,
    pub author_pubkey: String,
    pub created_at: u64,
    pub d_tag: String,
    pub target_pubkey: String,
    pub kinds: Vec<u16>,
    pub is_self_declaration: bool,
    pub content: String,
}

/// Parsed kind-scoped Trusted Attestors policy list (modern `30392..=30395`
/// `t=trusted-attestors` or legacy `31874`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedTrustedAttestors {
    pub event_id: String,
    pub kind: u16,
    pub author_pubkey: String,
    pub created_at: u64,
    pub d_tag: String,
    pub kinds: Vec<u16>,
    pub attestors: Vec<String>,
    pub is_provider_output: bool,
    pub subject_pubkey: Option<String>,
}

/// Pure-Rust human-friendly summary of any attested assertion event (including
/// structured JSON-content kinds such as `30301`, `30402`, `31870`, etc.).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssertionSummary {
    pub kind: u16,
    pub title: String,
    pub subtitle: Option<String>,
    pub fields: Vec<(String, String)>,
}

// ─── Tag Extraction Helpers ──────────────────────────────────────────────────

pub fn get_tag_value(event: &Event, name: &str) -> Option<String> {
    event
        .tags
        .iter()
        .find(|t| t.as_slice().first().map(String::as_str) == Some(name))
        .and_then(|t| t.as_slice().get(1))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn parse_unix_tag(event: &Event, name: &str) -> Option<u64> {
    get_tag_value(event, name)?.parse::<u64>().ok()
}

fn parse_assertion_ref_and_hint(event: &Event) -> (Option<AssertionRef>, Option<String>) {
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        let Some(k) = slice.first().map(String::as_str) else {
            continue;
        };
        let Some(v) = slice.get(1).map(|s| s.trim()).filter(|s| !s.is_empty()) else {
            continue;
        };
        let hint = slice
            .get(2)
            .map(|s| s.trim().to_string())
            .filter(|s| s.starts_with("wss://") || s.starts_with("ws://"));
        match k {
            "e" if v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit()) => {
                return (Some(AssertionRef::EventId(v.to_ascii_lowercase())), hint);
            }
            "a" if v.split(':').count() >= 3 => {
                return (Some(AssertionRef::Address(normalize_address(v))), hint);
            }
            _ => {}
        }
    }
    (None, None)
}

fn parse_k_tags(event: &Event) -> Vec<u16> {
    let mut set = BTreeSet::new();
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        if slice.first().map(String::as_str) == Some("k")
            && let Some(raw) = slice.get(1)
            && let Ok(k) = raw.trim().parse::<u16>()
        {
            set.insert(k);
        }
    }
    set.into_iter().collect()
}

fn parse_trusted_list_k_tags(event: &Event) -> Vec<u16> {
    let mut set = BTreeSet::new();
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        if slice.first().map(String::as_str) == Some("t")
            && let Some(raw) = slice.get(1)
            && let Some(rest) = raw.trim().strip_prefix(TL_TAG_KIND_PREFIX)
            && let Ok(k) = rest.parse::<u16>()
        {
            set.insert(k);
        }
    }
    set.into_iter().collect()
}

fn parse_p_pubkeys(event: &Event) -> Vec<String> {
    let mut out = Vec::new();
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        if slice.first().map(String::as_str) == Some("p")
            && let Some(raw) = slice.get(1)
            && let Ok(pk) = PublicKey::parse(raw.trim())
        {
            let hex = pk.to_hex();
            if !out.contains(&hex) {
                out.push(hex);
            }
        }
    }
    out
}

fn has_t_tag(event: &Event, expected: &str) -> bool {
    event.tags.iter().any(|t| {
        let s = t.as_slice();
        s.first().map(String::as_str) == Some("t")
            && s.get(1)
                .map(|v| v.trim().eq_ignore_ascii_case(expected))
                .unwrap_or(false)
    })
}

fn parse_subject_t_tag(event: &Event) -> Option<String> {
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        if slice.first().map(String::as_str) == Some("t")
            && let Some(raw) = slice.get(1)
            && let Some(rest) = raw.trim().strip_prefix(TL_TAG_SUBJECT_PREFIX)
            && let Ok(pk) = PublicKey::parse(rest.trim())
        {
            return Some(pk.to_hex());
        }
    }
    None
}

pub fn is_trusted_list_kind(kind: u16) -> bool {
    (KIND_TRUSTED_LIST_MIN..=KIND_TRUSTED_LIST_MAX).contains(&kind)
}

pub fn is_attestation_ecosystem_kind(kind: u16) -> bool {
    matches!(
        kind,
        KIND_ATTESTATION
            | KIND_ATTESTATION_REQUEST
            | KIND_ATTESTOR_RECOMMENDATION
            | KIND_TRUSTED_ATTESTORS_LEGACY
            | KIND_ATTESTOR_PROFICIENCY
            | KIND_TRUSTED_LIST_MIN..=KIND_TRUSTED_LIST_MAX
    )
}

// ─── Parsers ─────────────────────────────────────────────────────────────────

/// Parse a kind-`31871` Attestation event.
///
/// Interoperability rules:
/// - Missing `s` tag defaults to `Some(AttestationStatus::Valid)`.
/// - Malformed `s` tag stays `None` (never coerced to valid).
/// - Missing `e`/`a` is tolerated **only** when `status == Some(Revoked)` (for
///   revocation records that reference the prior attestation solely by `d` tag);
///   all other statuses require a valid `e` or `a` assertion reference.
pub fn parse_attestation(event: &Event) -> Option<ParsedAttestation> {
    if event.kind.as_u16() != KIND_ATTESTATION {
        return None;
    }
    let raw_s = event
        .tags
        .iter()
        .find(|t| t.as_slice().first().map(String::as_str) == Some("s"))
        .and_then(|t| t.as_slice().get(1))
        .map(String::as_str);

    let status = match raw_s {
        None => Some(AttestationStatus::Valid),
        Some(v) => AttestationStatus::parse(v),
    };

    let (assertion_ref, relay_hint) = parse_assertion_ref_and_hint(event);
    if assertion_ref.is_none() && status != Some(AttestationStatus::Revoked) {
        return None;
    }

    let d_tag = get_tag_value(event, "d").unwrap_or_default();
    Some(ParsedAttestation {
        event_id: event.id.to_hex(),
        attestor_pubkey: event.pubkey.to_hex(),
        created_at: event.created_at.as_secs(),
        d_tag,
        status,
        assertion_ref,
        relay_hint,
        valid_from: parse_unix_tag(event, "valid_from"),
        valid_to: parse_unix_tag(event, "valid_to"),
        expiration: parse_unix_tag(event, "expiration"),
        request_ref: get_tag_value(event, "request"),
        content: event.content.clone(),
    })
}

/// Parse a kind-`31872` Attestation Request event.
pub fn parse_attestation_request(event: &Event) -> Option<ParsedAttestationRequest> {
    if event.kind.as_u16() != KIND_ATTESTATION_REQUEST {
        return None;
    }
    let (assertion_ref, relay_hint) = parse_assertion_ref_and_hint(event);
    let assertion_ref = assertion_ref?;
    Some(ParsedAttestationRequest {
        event_id: event.id.to_hex(),
        requester_pubkey: event.pubkey.to_hex(),
        created_at: event.created_at.as_secs(),
        d_tag: get_tag_value(event, "d").unwrap_or_default(),
        assertion_ref,
        relay_hint,
        requested_attestors: parse_p_pubkeys(event),
        cashu_token: get_tag_value(event, "cashu_token"),
        content: event.content.clone(),
    })
}

/// Parse a singular Trusted Attestor edge or self-declared proficiency from
/// modern `30392..=30395` (`t=trusted-attestor`, or migration aliases
/// `t=attestor-recommendation` / `t=attestor-proficiency`) OR legacy `31873` / `11871`.
pub fn parse_trusted_attestor(event: &Event) -> Option<ParsedTrustedAttestor> {
    let k = event.kind.as_u16();
    let author = event.pubkey.to_hex();
    if is_trusted_list_kind(k) {
        let is_edge = has_t_tag(event, TL_TAG_TRUSTED_ATTESTOR)
            || has_t_tag(event, TL_ALIAS_RECOMMENDATION)
            || has_t_tag(event, TL_ALIAS_PROFICIENCY);
        if !is_edge {
            return None;
        }
        let target = parse_p_pubkeys(event)
            .into_iter()
            .next()
            .or_else(|| has_t_tag(event, TL_ALIAS_PROFICIENCY).then(|| author.clone()))?;
        let kinds = parse_trusted_list_k_tags(event);
        return Some(ParsedTrustedAttestor {
            event_id: event.id.to_hex(),
            kind: k,
            author_pubkey: author.clone(),
            created_at: event.created_at.as_secs(),
            d_tag: get_tag_value(event, "d").unwrap_or_default(),
            is_self_declaration: target == author,
            target_pubkey: target,
            kinds,
            content: event.content.clone(),
        });
    }
    if k == KIND_ATTESTOR_RECOMMENDATION {
        let target = parse_p_pubkeys(event).into_iter().next()?;
        let kinds = parse_k_tags(event);
        return Some(ParsedTrustedAttestor {
            event_id: event.id.to_hex(),
            kind: k,
            author_pubkey: author.clone(),
            created_at: event.created_at.as_secs(),
            d_tag: get_tag_value(event, "d").unwrap_or_default(),
            is_self_declaration: target == author,
            target_pubkey: target,
            kinds,
            content: event.content.clone(),
        });
    }
    if k == KIND_ATTESTOR_PROFICIENCY {
        let kinds = parse_k_tags(event);
        return Some(ParsedTrustedAttestor {
            event_id: event.id.to_hex(),
            kind: k,
            author_pubkey: author.clone(),
            created_at: event.created_at.as_secs(),
            d_tag: String::new(),
            is_self_declaration: true,
            target_pubkey: author,
            kinds,
            content: event.content.clone(),
        });
    }
    None
}

/// Parse a kind-scoped Trusted Attestors list from modern `30392..=30395`
/// (`t=trusted-attestors`) OR legacy `31874`.
pub fn parse_trusted_attestors(event: &Event) -> Option<ParsedTrustedAttestors> {
    let k = event.kind.as_u16();
    if is_trusted_list_kind(k) {
        if !has_t_tag(event, TL_TAG_TRUSTED_ATTESTORS) {
            return None;
        }
        let kinds = parse_trusted_list_k_tags(event);
        if kinds.is_empty() {
            return None;
        }
        let subject_pubkey = parse_subject_t_tag(event);
        let d_tag = get_tag_value(event, "d").unwrap_or_default();
        let is_provider_output = subject_pubkey.is_some();
        return Some(ParsedTrustedAttestors {
            event_id: event.id.to_hex(),
            kind: k,
            author_pubkey: event.pubkey.to_hex(),
            created_at: event.created_at.as_secs(),
            d_tag,
            kinds,
            attestors: parse_p_pubkeys(event),
            is_provider_output,
            subject_pubkey,
        });
    }
    if k == KIND_TRUSTED_ATTESTORS_LEGACY {
        let kinds = parse_k_tags(event);
        if kinds.is_empty() {
            return None;
        }
        return Some(ParsedTrustedAttestors {
            event_id: event.id.to_hex(),
            kind: k,
            author_pubkey: event.pubkey.to_hex(),
            created_at: event.created_at.as_secs(),
            d_tag: get_tag_value(event, "d").unwrap_or_default(),
            kinds,
            attestors: parse_p_pubkeys(event),
            is_provider_output: false,
            subject_pubkey: None,
        });
    }
    None
}

/// Standard OpenTimestamps v1 magic header (31 bytes).
const OTS_HEADER_MAGIC: &[u8; 31] = b"\x00OpenTimestamps\x00\x00Proof\x00\xbf\x89\xe2\xe8\x84\xe8\x92\x94";

/// Whether `event` is a structurally valid NIP-03 kind-`1040` OpenTimestamps
/// proof referencing `target_event_id_hex`.
///
/// Validates:
/// 1. Kind `1040` with matching `e` tag for `target_event_id_hex`
/// 2. Valid base64 OTS v1 payload (`>= 66` bytes)
/// 3. 31-byte OTS header magic, version byte `0x01`, SHA-256 hash op `0x08`
/// 4. 32-byte committed digest equal to the raw `target_event_id_hex` bytes
///
/// Note: this verifies structural commitment to the event ID only; it does not
/// verify Bitcoin block headers.
pub fn is_ots_anchor_for(event: &Event, target_event_id_hex: &str) -> bool {
    use base64::Engine as _;

    if event.kind.as_u16() != KIND_OTS_ATTESTATION {
        return false;
    }
    let needle = target_event_id_hex.trim().to_ascii_lowercase();
    let Ok(target_bytes) = hex::decode(&needle) else {
        return false;
    };
    if target_bytes.len() != 32 {
        return false;
    }
    let has_e_tag = event.tags.iter().any(|t| {
        let s = t.as_slice();
        s.first().map(String::as_str) == Some("e")
            && s.get(1)
                .map(|v| v.trim().eq_ignore_ascii_case(&needle))
                .unwrap_or(false)
    });
    if !has_e_tag {
        return false;
    }
    let trimmed = event.content.trim();
    if trimmed.is_empty() {
        return false;
    }
    let Ok(proof) = base64::engine::general_purpose::STANDARD.decode(trimmed) else {
        return false;
    };
    // 31-byte magic + 1-byte version (0x01) + 1-byte hash op (0x08 SHA-256)
    // + 32-byte digest + >= 1 proof byte.
    if proof.len() < 66 {
        return false;
    }
    &proof[0..31] == OTS_HEADER_MAGIC
        && proof[31] == 0x01
        && proof[32] == 0x08
        && proof[33..65] == target_bytes[..]
}

// ─── Dual-Read & Replaceable Conflict Resolution ─────────────────────────────

/// Compare two replaceable/dual-format records to determine if `candidate`
/// should supersede `incumbent`:
/// 1. Strictly newer `created_at` wins.
/// 2. On equal `created_at`, modern Trusted Lists (`30392..=30395`) beat legacy kinds.
/// 3. On equal `created_at` and equal tier, NIP-01 tie-break: lexicographically lower `event_id` wins.
fn supersedes_record(
    cand_created_at: u64,
    cand_is_modern: bool,
    cand_event_id: &str,
    inc_created_at: u64,
    inc_is_modern: bool,
    inc_event_id: &str,
) -> bool {
    if cand_created_at != inc_created_at {
        return cand_created_at > inc_created_at;
    }
    if cand_is_modern != inc_is_modern {
        return cand_is_modern;
    }
    cand_event_id < inc_event_id
}

/// Deduplicate & resolve kind-`31871` attestations by `(attestor_pubkey, d_tag)`
/// using NIP-01 addressable replacement rules (newest `created_at`, lowest `event_id`
/// tiebreak). If a newer revocation omits `e`/`a`, it inherits the superseded
/// record's `assertion_ref` so the target's view accurately flips to `Revoked`.
pub fn resolve_attestations(events: &[Event]) -> Vec<ParsedAttestation> {
    let mut by_slot: HashMap<(String, String), ParsedAttestation> = HashMap::new();
    for ev in events {
        let Some(parsed) = parse_attestation(ev) else {
            continue;
        };
        let slot = (parsed.attestor_pubkey.clone(), parsed.d_tag.clone());
        match by_slot.get_mut(&slot) {
            Some(incumbent) => {
                if supersedes_record(
                    parsed.created_at,
                    true,
                    &parsed.event_id,
                    incumbent.created_at,
                    true,
                    &incumbent.event_id,
                ) {
                    let mut next = parsed;
                    if next.assertion_ref.is_none() {
                        next.assertion_ref = incumbent.assertion_ref.clone();
                    }
                    *incumbent = next;
                } else if incumbent.assertion_ref.is_none() && parsed.assertion_ref.is_some() {
                    incumbent.assertion_ref = parsed.assertion_ref;
                }
            }
            None => {
                by_slot.insert(slot, parsed);
            }
        }
    }
    let mut out: Vec<ParsedAttestation> = by_slot.into_values().collect();
    out.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| a.event_id.cmp(&b.event_id))
    });
    out
}

/// Dual-read merge of kind-scoped Trusted Attestors lists (`30392..=30395` +
/// legacy `31874`) for a single `(author, subject_pubkey, assertion_kind)` slot.
pub fn merge_trusted_attestors(
    trusted_lists: &[ParsedTrustedAttestors],
    legacy: &[ParsedTrustedAttestors],
) -> Vec<ParsedTrustedAttestors> {
    let mut best: HashMap<(String, Option<String>, u16), ParsedTrustedAttestors> = HashMap::new();
    for item in trusted_lists.iter().chain(legacy.iter()) {
        let is_modern = is_trusted_list_kind(item.kind);
        for &assertion_kind in &item.kinds {
            let key = (
                item.author_pubkey.clone(),
                item.subject_pubkey.clone(),
                assertion_kind,
            );
            match best.get(&key) {
                Some(inc)
                    if !supersedes_record(
                        item.created_at,
                        is_modern,
                        &item.event_id,
                        inc.created_at,
                        is_trusted_list_kind(inc.kind),
                        &inc.event_id,
                    ) => {}
                _ => {
                    let mut scoped = item.clone();
                    scoped.kinds = vec![assertion_kind];
                    best.insert(key, scoped);
                }
            }
        }
    }
    let mut out: Vec<ParsedTrustedAttestors> = best.into_values().collect();
    out.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| a.event_id.cmp(&b.event_id))
    });
    out
}

/// Dual-read merge of singular Trusted Attestor / Proficiency edges (`30392` +
/// legacy `31873` / `11871`), keyed by `(author_pubkey, target_pubkey)`.
pub fn merge_trusted_attestor_edges(
    trusted_lists: &[ParsedTrustedAttestor],
    legacy: &[ParsedTrustedAttestor],
) -> Vec<ParsedTrustedAttestor> {
    let mut best: HashMap<(String, String), ParsedTrustedAttestor> = HashMap::new();
    for item in trusted_lists.iter().chain(legacy.iter()) {
        let is_modern = is_trusted_list_kind(item.kind);
        let key = (item.author_pubkey.clone(), item.target_pubkey.clone());
        match best.get(&key) {
            Some(inc)
                if !supersedes_record(
                    item.created_at,
                    is_modern,
                    &item.event_id,
                    inc.created_at,
                    is_trusted_list_kind(inc.kind),
                    &inc.event_id,
                ) => {}
            _ => {
                best.insert(key, item.clone());
            }
        }
    }
    let mut out: Vec<ParsedTrustedAttestor> = best.into_values().collect();
    out.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| a.event_id.cmp(&b.event_id))
    });
    out
}

// ─── Builders (with Dual-Write Support) ──────────────────────────────────────

/// Build a kind-`31871` Attestation `EventBuilder`.
///
/// Always includes the target `e`/`a` tag — even when `status == Revoked` — so
/// relays index the revocation under `#e` / `#a` queries cleanly.
#[allow(clippy::too_many_arguments)]
pub fn build_attestation_builder(
    d_tag: &str,
    assertion_ref: &AssertionRef,
    relay_hint: Option<&str>,
    status: AttestationStatus,
    valid_from: Option<u64>,
    valid_to: Option<u64>,
    expiration: Option<u64>,
    request_ref: Option<&str>,
    content: &str,
) -> EventBuilder {
    let mut tags = vec![Tag::identifier(d_tag)];
    let mut ref_vals = vec![assertion_ref.value().to_string()];
    if let Some(hint) = relay_hint.map(str::trim).filter(|s| !s.is_empty()) {
        ref_vals.push(hint.to_string());
    }
    tags.push(Tag::custom(assertion_ref.tag_name(), ref_vals));
    tags.push(Tag::custom("s", vec![status.as_str().to_string()]));
    if let Some(vf) = valid_from {
        tags.push(Tag::custom("valid_from", vec![vf.to_string()]));
    }
    if let Some(vt) = valid_to {
        tags.push(Tag::custom("valid_to", vec![vt.to_string()]));
    }
    if let Some(exp) = expiration {
        tags.push(Tag::custom("expiration", vec![exp.to_string()]));
    }
    if let Some(req) = request_ref.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("request", vec![req.to_string()]));
    }
    tags.push(Tag::custom(
        "alt",
        vec![format!("Attestation ({})", status.label())],
    ));
    EventBuilder::new(Kind::Custom(KIND_ATTESTATION), content).tags(tags)
}

/// Build a kind-`31872` Attestation Request `EventBuilder`.
pub fn build_attestation_request_builder(
    d_tag: &str,
    assertion_ref: &AssertionRef,
    relay_hint: Option<&str>,
    requested_attestors: &[String],
    cashu_token: Option<&str>,
    content: &str,
) -> EventBuilder {
    let mut tags = vec![Tag::identifier(d_tag)];
    let mut ref_vals = vec![assertion_ref.value().to_string()];
    if let Some(hint) = relay_hint.map(str::trim).filter(|s| !s.is_empty()) {
        ref_vals.push(hint.to_string());
    }
    tags.push(Tag::custom(assertion_ref.tag_name(), ref_vals));
    let mut seen = BTreeSet::new();
    for raw_pk in requested_attestors {
        if let Ok(pk) = PublicKey::parse(raw_pk.trim()) {
            let hex = pk.to_hex();
            if seen.insert(hex.clone()) {
                tags.push(Tag::custom("p", vec![hex]));
            }
        }
    }
    if let Some(tok) = cashu_token.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("cashu_token", vec![tok.to_string()]));
    }
    tags.push(Tag::custom("alt", vec!["Attestation Request".to_string()]));
    EventBuilder::new(Kind::Custom(KIND_ATTESTATION_REQUEST), content).tags(tags)
}

/// Build dual-write builders for an Attestor Recommendation:
/// 1. Modern Trusted Lists `30392` (`d=trusted-attestor:<target>`, `t=trusted-attestor`, `t=k:<kind>`, `p=<target>`)
/// 2. Legacy `31873` (`d=<target>`, `p=<target>`, `k=<kind>`)
pub fn build_dual_write_recommendation_builders(
    target_pubkey_hex: &str,
    kinds: &[u16],
    content: &str,
) -> Result<(EventBuilder, EventBuilder), String> {
    let pk = PublicKey::parse(target_pubkey_hex.trim())
        .map_err(|e| format!("Invalid target pubkey: {e}"))?;
    let hex = pk.to_hex();
    let dedup_kinds: Vec<u16> = kinds.iter().copied().collect::<BTreeSet<_>>().into_iter().collect();

    let mut modern_tags = vec![
        Tag::identifier(format!("{TL_TAG_TRUSTED_ATTESTOR}:{hex}")),
        Tag::custom("t", vec![TL_TAG_TRUSTED_ATTESTOR.to_string()]),
        Tag::custom("p", vec![hex.clone()]),
    ];
    for k in &dedup_kinds {
        modern_tags.push(Tag::custom("t", vec![format!("{TL_TAG_KIND_PREFIX}{k}")]));
    }
    let modern = EventBuilder::new(Kind::Custom(KIND_TRUSTED_LIST_MIN), content).tags(modern_tags);

    let mut legacy_tags = vec![Tag::identifier(&hex), Tag::custom("p", vec![hex])];
    for k in &dedup_kinds {
        legacy_tags.push(Tag::custom("k", vec![k.to_string()]));
    }
    let legacy =
        EventBuilder::new(Kind::Custom(KIND_ATTESTOR_RECOMMENDATION), content).tags(legacy_tags);

    Ok((modern, legacy))
}

/// Build dual-write builders for an Attestor Proficiency Declaration (self-claim):
/// 1. Modern Trusted Lists `30392` (`d=trusted-attestor:<author>`, `t=trusted-attestor`, `t=k:<kind>`, `p=<author>`)
/// 2. Legacy `11871` (`k=<kind>`)
pub fn build_dual_write_proficiency_builders(
    author_pubkey_hex: &str,
    kinds: &[u16],
    content: &str,
) -> Result<(EventBuilder, EventBuilder), String> {
    let pk = PublicKey::parse(author_pubkey_hex.trim())
        .map_err(|e| format!("Invalid author pubkey: {e}"))?;
    let hex = pk.to_hex();
    let dedup_kinds: Vec<u16> = kinds.iter().copied().collect::<BTreeSet<_>>().into_iter().collect();

    let mut modern_tags = vec![
        Tag::identifier(format!("{TL_TAG_TRUSTED_ATTESTOR}:{hex}")),
        Tag::custom("t", vec![TL_TAG_TRUSTED_ATTESTOR.to_string()]),
        Tag::custom("p", vec![hex]),
    ];
    for k in &dedup_kinds {
        modern_tags.push(Tag::custom("t", vec![format!("{TL_TAG_KIND_PREFIX}{k}")]));
    }
    let modern = EventBuilder::new(Kind::Custom(KIND_TRUSTED_LIST_MIN), content).tags(modern_tags);

    let legacy_tags: Vec<Tag> = dedup_kinds
        .iter()
        .map(|k| Tag::custom("k", vec![k.to_string()]))
        .collect();
    let legacy =
        EventBuilder::new(Kind::Custom(KIND_ATTESTOR_PROFICIENCY), content).tags(legacy_tags);

    Ok((modern, legacy))
}

/// Build a kind-`30392` Trusted Attestors policy list (`d=trusted-attestors:<kind>`,
/// `t=trusted-attestors`, `t=k:<kind>`, repeatable `p`).
pub fn build_trusted_attestors_builder(assertion_kind: u16, attestor_pubkeys: &[String]) -> EventBuilder {
    let mut tags = vec![
        Tag::identifier(format!("{TL_TAG_TRUSTED_ATTESTORS}:{assertion_kind}")),
        Tag::custom("t", vec![TL_TAG_TRUSTED_ATTESTORS.to_string()]),
        Tag::custom("t", vec![format!("{TL_TAG_KIND_PREFIX}{assertion_kind}")]),
    ];
    let mut seen = BTreeSet::new();
    for raw in attestor_pubkeys {
        if let Ok(pk) = PublicKey::parse(raw.trim()) {
            let hex = pk.to_hex();
            if seen.insert(hex.clone()) {
                tags.push(Tag::custom("p", vec![hex]));
            }
        }
    }
    EventBuilder::new(Kind::Custom(KIND_TRUSTED_LIST_MIN), "").tags(tags)
}

/// Build a kind-`10040` Trusted Lists Service Provider delegation tag:
/// `["30392:k:<assertion_kind>", "<provider_pubkey_hex>", "<relay_hint>"]`
/// (or bare `["30392", "<provider_pubkey_hex>", "<relay_hint>"]` when `assertion_kind` is `None`).
pub fn build_trusted_provider_delegation_tag(
    list_kind: u16,
    assertion_kind: Option<u16>,
    provider_pubkey_hex: &str,
    relay_hint: Option<&str>,
) -> Result<Tag, String> {
    if !is_trusted_list_kind(list_kind) {
        return Err(format!(
            "list_kind must be within {KIND_TRUSTED_LIST_MIN}..={KIND_TRUSTED_LIST_MAX}"
        ));
    }
    let pk = PublicKey::parse(provider_pubkey_hex.trim())
        .map_err(|e| format!("Invalid provider pubkey: {e}"))?;
    let selector = match assertion_kind {
        Some(k) => format!("{list_kind}:{TL_TAG_KIND_PREFIX}{k}"),
        None => list_kind.to_string(),
    };
    let mut vals = vec![pk.to_hex()];
    if let Some(hint) = relay_hint
        .map(str::trim)
        .filter(|r| r.starts_with("wss://") || r.starts_with("ws://"))
    {
        vals.push(hint.to_string());
    }
    Ok(Tag::custom(selector, vals))
}

// ─── Assertion Event Summarizer ──────────────────────────────────────────────

/// Summarize any Nostr assertion event into a readable title, subtitle, and
/// key-value fields so custom JSON assertion kinds (e.g. `30301`, `30402`,
/// `31870`) display cleanly instead of raw JSON blobs.
pub fn describe_assertion_event(event: &Event) -> AssertionSummary {
    let kind = event.kind.as_u16();
    let title_tag = get_tag_value(event, "title")
        .or_else(|| get_tag_value(event, "name"))
        .or_else(|| get_tag_value(event, "subject"));
    let summary_tag = get_tag_value(event, "summary")
        .or_else(|| get_tag_value(event, "alt"))
        .or_else(|| get_tag_value(event, "description"));

    let mut fields: Vec<(String, String)> = Vec::new();
    if let Some(d) = get_tag_value(event, "d") {
        fields.push(("Identifier".to_string(), d));
    }

    let trimmed = event.content.trim();
    if trimmed.starts_with('{')
        && let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(trimmed)
    {
        let json_title = map
            .get("title")
            .or_else(|| map.get("name"))
            .or_else(|| map.get("app_name"))
            .or_else(|| map.get("claim"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let json_sub = map
            .get("summary")
            .or_else(|| map.get("description"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        for (k, v) in map.iter().take(8) {
            if matches!(k.as_str(), "title" | "name" | "summary" | "description") {
                continue;
            }
            let rendered = match v {
                serde_json::Value::String(s) => s.clone(),
                serde_json::Value::Number(n) => n.to_string(),
                serde_json::Value::Bool(b) => b.to_string(),
                _ => continue,
            };
            if !rendered.is_empty() && rendered.len() <= 160 {
                fields.push((k.replace('_', " "), rendered));
            }
        }
        let title = title_tag
            .or(json_title)
            .unwrap_or_else(|| format!("Assertion (kind {kind})"));
        let subtitle = summary_tag.or(json_sub);
        return AssertionSummary {
            kind,
            title,
            subtitle,
            fields,
        };
    }

    let snippet = if trimmed.is_empty() {
        None
    } else if trimmed.chars().count() <= 180 {
        Some(trimmed.to_string())
    } else {
        Some(format!("{}…", trimmed.chars().take(179).collect::<String>()))
    };

    let title = title_tag
        .or_else(|| summary_tag.clone())
        .or_else(|| snippet.clone())
        .unwrap_or_else(|| format!("Event (kind {kind})"));
    let subtitle = if summary_tag.as_deref() == Some(title.as_str()) {
        snippet.filter(|s| s != &title)
    } else {
        summary_tag.or_else(|| snippet.filter(|s| s != &title))
    };

    AssertionSummary {
        kind,
        title,
        subtitle,
        fields,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;
    use nostr::types::Timestamp;
    use nostr::key::Keys;

    #[test]
    fn parse_attestation_defaults_missing_s_and_keeps_malformed_none() {
        let keys = Keys::generate();
        let target_id = "a".repeat(64);
        let no_s = EventBuilder::new(Kind::Custom(KIND_ATTESTATION), "looks good")
            .tags(vec![
                Tag::identifier("att-1"),
                Tag::custom("e", vec![target_id.clone()]),
            ])
            .finalize(&keys)
            .unwrap();
        let parsed = parse_attestation(&no_s).expect("missing s defaults to valid");
        assert_eq!(parsed.status, Some(AttestationStatus::Valid));
        assert_eq!(parsed.assertion_ref, Some(AssertionRef::EventId(target_id.clone())));

        let bad_s = EventBuilder::new(Kind::Custom(KIND_ATTESTATION), "")
            .tags(vec![
                Tag::identifier("att-2"),
                Tag::custom("e", vec![target_id]),
                Tag::custom("s", vec!["bogus_status"]),
            ])
            .finalize(&keys)
            .unwrap();
        let parsed_bad = parse_attestation(&bad_s).expect("parses with unknown status");
        assert_eq!(parsed_bad.status, None);
        assert_eq!(parsed_bad.effective_validity(1_800_000_000, None), EffectiveValidity::Unknown);
    }

    #[test]
    fn validity_window_evaluates_all_lifecycle_states() {
        let keys = Keys::generate();
        let target = AssertionRef::EventId("b".repeat(64));
        let ev = build_attestation_builder(
            "d1",
            &target,
            Some("wss://relay.attestr.xyz"),
            AttestationStatus::Valid,
            Some(2_000),
            Some(3_000),
            Some(2_800),
            None,
            "verified",
        )
        .custom_created_at(Timestamp::from(1_500))
        .finalize(&keys)
        .unwrap();
        let parsed = parse_attestation(&ev).unwrap();
        assert_eq!(
            parsed.effective_validity(1_999, Some(1_000)),
            EffectiveValidity::NotYetValid { valid_from: 2_000 }
        );
        assert_eq!(parsed.effective_validity(2_500, Some(1_000)), EffectiveValidity::Valid);
        // NIP-40 expiration (2_800) bounds validity before valid_to (3_000).
        assert_eq!(
            parsed.effective_validity(2_801, Some(1_000)),
            EffectiveValidity::Expired { valid_to: 2_800 }
        );
    }

    #[test]
    fn revocation_tolerates_missing_ref_and_supersedes_prior_slot() {
        let keys = Keys::generate();
        let target_id = "c".repeat(64);
        let original = build_attestation_builder(
            "slot-1",
            &AssertionRef::EventId(target_id.clone()),
            None,
            AttestationStatus::Valid,
            None,
            None,
            None,
            None,
            "confirmed",
        )
        .custom_created_at(Timestamp::from(100))
        .finalize(&keys)
        .unwrap();

        // External client revocation omitting e/a tag (per spec worked example).
        let bare_revoke = EventBuilder::new(Kind::Custom(KIND_ATTESTATION), "withdrawn")
            .tags(vec![
                Tag::identifier("slot-1"),
                Tag::custom("s", vec!["revoked"]),
            ])
            .custom_created_at(Timestamp::from(200))
            .finalize(&keys)
            .unwrap();

        let resolved = resolve_attestations(&[original, bare_revoke]);
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].status, Some(AttestationStatus::Revoked));
        assert_eq!(
            resolved[0].assertion_ref,
            Some(AssertionRef::EventId(target_id))
        );

        // Our own revocation builder ALWAYS preserves e/a for relay indexing.
        let our_revoke = build_attestation_builder(
            "slot-1",
            &AssertionRef::EventId("d".repeat(64)),
            None,
            AttestationStatus::Revoked,
            None,
            None,
            None,
            None,
            "withdrawn",
        )
        .finalize(&keys)
        .unwrap();
        let parsed_ours = parse_attestation(&our_revoke).unwrap();
        assert_eq!(
            parsed_ours.assertion_ref,
            Some(AssertionRef::EventId("d".repeat(64)))
        );
    }

    #[test]
    fn dual_read_prefers_newest_and_breaks_ties_for_trusted_lists() {
        let author = Keys::generate();
        let target = Keys::generate().public_key().to_hex();
        let (modern_b, legacy_b) =
            build_dual_write_recommendation_builders(&target, &[1, 30023], "good").unwrap();
        let modern_ev = modern_b
            .custom_created_at(Timestamp::from(500))
            .finalize(&author)
            .unwrap();
        let legacy_ev = legacy_b
            .custom_created_at(Timestamp::from(500))
            .finalize(&author)
            .unwrap();

        let m = parse_trusted_attestor(&modern_ev).unwrap();
        let l = parse_trusted_attestor(&legacy_ev).unwrap();
        assert_eq!(m.kinds, vec![1, 30023]);
        assert_eq!(l.kinds, vec![1, 30023]);
        assert!(!m.is_self_declaration);

        let merged = merge_trusted_attestor_edges(&[m], &[l]);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].kind, KIND_TRUSTED_LIST_MIN);
    }

    #[test]
    fn proficiency_self_claim_and_trusted_attestors_round_trip() {
        let keys = Keys::generate();
        let my_hex = keys.public_key().to_hex();
        let (prof_modern, prof_legacy) =
            build_dual_write_proficiency_builders(&my_hex, &[1, 30402], "commerce verifier")
                .unwrap();
        let pm = parse_trusted_attestor(&prof_modern.finalize(&keys).unwrap()).unwrap();
        let pl = parse_trusted_attestor(&prof_legacy.finalize(&keys).unwrap()).unwrap();
        assert!(pm.is_self_declaration);
        assert!(pl.is_self_declaration);
        assert_eq!(pm.kinds, vec![1, 30402]);
        assert_eq!(pl.kinds, vec![1, 30402]);

        let att1 = Keys::generate().public_key().to_hex();
        let list_ev = build_trusted_attestors_builder(30402, std::slice::from_ref(&att1))
            .finalize(&keys)
            .unwrap();
        let parsed_list = parse_trusted_attestors(&list_ev).unwrap();
        assert_eq!(parsed_list.kinds, vec![30402]);
        assert_eq!(parsed_list.attestors, vec![att1]);
        assert!(!parsed_list.is_provider_output);
    }

    #[test]
    fn describes_structured_json_assertion_cleanly() {
        let keys = Keys::generate();
        let ev = EventBuilder::new(
            Kind::Custom(30301),
            r#"{"app_name":"nostr.blue","version":"0.8.24","verified_build":true}"#,
        )
        .tags(vec![Tag::identifier("nostr.blue-0.8.24")])
        .finalize(&keys)
        .unwrap();
        let summary = describe_assertion_event(&ev);
        assert_eq!(summary.title, "nostr.blue");
        assert!(summary.fields.iter().any(|(k, v)| k == "version" && v == "0.8.24"));
    }

    #[test]
    fn is_ots_anchor_for_validates_ots_v1_header_and_digest() {
        use base64::Engine as _;
        let keys = Keys::generate();
        let target_hex = "ab".repeat(32);
        let target_bytes = hex::decode(&target_hex).unwrap();

        let mut valid_ots = Vec::new();
        valid_ots.extend_from_slice(OTS_HEADER_MAGIC);
        valid_ots.push(0x01); // version 1
        valid_ots.push(0x08); // SHA-256
        valid_ots.extend_from_slice(&target_bytes);
        valid_ots.push(0x00); // proof op byte
        let valid_b64 = base64::engine::general_purpose::STANDARD.encode(&valid_ots);

        let make_ots = |content: &str| {
            EventBuilder::new(Kind::Custom(KIND_OTS_ATTESTATION), content)
                .tag(Tag::custom("e", vec![target_hex.clone()]))
                .finalize(&keys)
                .unwrap()
        };

        assert!(is_ots_anchor_for(&make_ots(&valid_b64), &target_hex));
        // Arbitrary non-OTS strings must be rejected.
        assert!(!is_ots_anchor_for(&make_ots("x"), &target_hex));
        assert!(!is_ots_anchor_for(&make_ots("!!!not-base64!!!"), &target_hex));

        // Wrong magic rejected.
        let mut bad_magic = valid_ots.clone();
        bad_magic[1] = b'X';
        assert!(!is_ots_anchor_for(
            &make_ots(&base64::engine::general_purpose::STANDARD.encode(&bad_magic)),
            &target_hex
        ));

        // Wrong hash op rejected.
        let mut bad_op = valid_ots.clone();
        bad_op[32] = 0x02;
        assert!(!is_ots_anchor_for(
            &make_ots(&base64::engine::general_purpose::STANDARD.encode(&bad_op)),
            &target_hex
        ));

        // Mismatched event ID digest rejected.
        let mut wrong_digest = valid_ots;
        wrong_digest[33] ^= 0xff;
        assert!(!is_ots_anchor_for(
            &make_ots(&base64::engine::general_purpose::STANDARD.encode(&wrong_digest)),
            &target_hex
        ));
    }
}
