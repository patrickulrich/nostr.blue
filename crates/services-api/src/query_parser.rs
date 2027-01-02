use core::str::FromStr;
use nostr::filter::SingleLetterTag;
use nostr::nips::nip05::Nip05Address;
use nostr::nips::nip19::Nip19;
use nostr::nips::nip73::ExternalContentId;
use nostr::prelude::*;

#[derive(Clone, Debug, PartialEq)]
pub enum SearchType {
    FullText(Box<ParsedSearchQuery>),
    ProfileLookup {
        pubkey: PublicKey,
        relays: Vec<String>,
    },
    NoteLookup {
        event_id: EventId,
        author: Option<PublicKey>,
        relays: Vec<String>,
    },
    /// Ambiguous 64-character hex identifier that could be either an event ID
    /// or (when it lies on secp256k1) a public key. Callers resolve existence
    /// before routing rather than assuming profile-only.
    HexLookup {
        event_id: EventId,
        pubkey: Option<PublicKey>,
    },
    AddressLookup {
        coordinate: Coordinate,
        relays: Vec<String>,
    },
    /// Direct NIP-05 internet identifier lookup (`user@domain.tld` or `@domain.tld`).
    Nip05Lookup {
        name: String,
        domain: String,
        address: String,
    },
    Hashtag(String),
}

/// Pseudo-kind predicates evaluated client-side (and used to expand relay kind scopes).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PseudoKind {
    /// `kind:reply` — events referencing another event via an `e` tag.
    Reply,
    /// `kind:media` — events carrying `imeta` tags, media kinds, or embedded image/video URLs.
    Media,
}

impl PseudoKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Reply => "reply",
            Self::Media => "media",
        }
    }
}

/// Sort mode understood by Web-of-Trust NIP-50 search relays (`sort:rank` / `sort:recent`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WotSort {
    Rank,
    Recent,
}

/// Relay-specific NIP-50 query formatting dialect.
///
/// Extensions such as `observer:`, `sort:rank`, `filter:rank:gte:`, `include:spam`,
/// `-exclude`, and `"exact phrase"` are emitted only for relays that advertise
/// Web-of-Trust NIP-50 support so standard NIP-50 indexes are never poisoned by
/// unrecognized tokens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchRelayDialect {
    BrainstormWot {
        observer_hex: Option<String>,
        sort: WotSort,
        min_rank: Option<u32>,
        include_spam: bool,
    },
    StandardNip50,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParsedSearchQuery {
    pub raw: String,
    pub text: String,
    pub free_terms: Vec<String>,
    pub exact_phrases: Vec<String>,
    /// Disjunctive `OR` alternative groups (e.g. `bitcoin OR lightning` -> `[["bitcoin", "lightning"]]`).
    /// Each group is ANDed with `free_terms`, `exact_phrases`, and other groups; within a group
    /// at least one alternative must match.
    pub or_groups: Vec<Vec<String>>,
    pub authors: Vec<PublicKey>,
    pub author_names: Vec<String>,
    /// Raw or normalized `to:<npub|hex|nip05|name>` values matching NIP-01 `p` tags.
    pub to_mentions: Vec<String>,
    /// Resolved `PublicKey`s extracted from `to:` mentions (npub/nprofile/hex or resolved names).
    pub to_pubkeys: Vec<PublicKey>,
    pub kinds: Vec<Kind>,
    /// Client-evaluated pseudo-kinds (`kind:reply`, `kind:media`).
    pub pseudo_kinds: Vec<PseudoKind>,
    pub since: Option<Timestamp>,
    pub until: Option<Timestamp>,
    pub hashtags: Vec<String>,
    /// NIP-32 `label:<l>` values matching `l` tags.
    pub labels: Vec<String>,
    /// NIP-32 `L:<ns>` namespace values matching `L` tags.
    pub label_namespaces: Vec<String>,
    /// NIP-29 `group:<id>` values matching `h` tags.
    pub groups: Vec<String>,
    /// NIP-73 external content scopes (`site:`, `isbn:`, `doi:`, `geo:`, `isan:`, `podcast:guid:`).
    pub external_ids: Vec<ExternalContentId>,
    pub exclude_terms: Vec<String>,
    pub language: Option<String>,
    pub domain: Option<String>,
    pub observer: Option<String>,
    pub sort: Option<WotSort>,
    pub min_rank: Option<u32>,
    pub include_spam: bool,
}

fn nip19_to_search_type(nip19: Nip19) -> Option<SearchType> {
    match nip19 {
        Nip19::Pubkey(pk) => Some(SearchType::ProfileLookup {
            pubkey: pk,
            relays: vec![],
        }),
        Nip19::Profile(p) => Some(SearchType::ProfileLookup {
            pubkey: p.public_key,
            relays: p.relays.iter().map(|r| r.to_string()).collect(),
        }),
        Nip19::EventId(id) => Some(SearchType::NoteLookup {
            event_id: id,
            author: None,
            relays: vec![],
        }),
        Nip19::Event(e) => Some(SearchType::NoteLookup {
            event_id: e.event_id,
            author: e.author,
            relays: e.relays.iter().map(|r| r.to_string()).collect(),
        }),
        Nip19::Coordinate(c) => Some(SearchType::AddressLookup {
            coordinate: c.coordinate,
            relays: c.relays.iter().map(|r| r.to_string()).collect(),
        }),
        // Never route secret keys (`nsec1...`) as lookups.
        _ => None,
    }
}

fn try_parse_public_nip19(raw: &str) -> Option<(String, Nip19)> {
    let cleaned = raw
        .trim()
        .trim_end_matches(['/', '?', '#', '.', ',', ')', ']']);
    let stripped = cleaned
        .strip_prefix("nostr:")
        .or_else(|| cleaned.strip_prefix("NOSTR:"))
        .unwrap_or(cleaned);
    let lower_prefix = stripped.get(..9).unwrap_or(stripped).to_ascii_lowercase();
    if !(lower_prefix.starts_with("npub1")
        || lower_prefix.starts_with("nprofile1")
        || lower_prefix.starts_with("note1")
        || lower_prefix.starts_with("nevent1")
        || lower_prefix.starts_with("naddr1"))
    {
        return None;
    }
    let nip19 = Nip19::from_bech32(stripped).ok()?;
    match &nip19 {
        Nip19::Pubkey(_)
        | Nip19::Profile(_)
        | Nip19::EventId(_)
        | Nip19::Event(_)
        | Nip19::Coordinate(_) => Some((stripped.to_string(), nip19)),
        _ => None,
    }
}

/// Extract a single embedded public NIP-19 entity (`npub1`, `nprofile1`, `note1`,
/// `nevent1`, `naddr1`) from a single-token HTTP(S) web URL such as
/// `https://nostr.blue/npub1...` or `https://gateway.example/nevent1...`.
pub fn extract_nip19_from_url(input: &str) -> Option<(String, Nip19)> {
    let trimmed = input.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if !(lower.starts_with("https://") || lower.starts_with("http://")) {
        return None;
    }
    let parsed = url::Url::parse(trimmed).ok()?;
    if let Some(segments) = parsed.path_segments() {
        for seg in segments {
            if let Some(found) = try_parse_public_nip19(seg) {
                return Some(found);
            }
            if let Ok(decoded) = urlencoding::decode(seg)
                && let Some(found) = try_parse_public_nip19(&decoded)
            {
                return Some(found);
            }
        }
    }
    for (_, val) in parsed.query_pairs() {
        if let Some(found) = try_parse_public_nip19(&val) {
            return Some(found);
        }
    }
    if let Some(frag) = parsed.fragment()
        && let Some(found) = try_parse_public_nip19(frag)
    {
        return Some(found);
    }
    None
}

/// Extract the bare public NIP-19 bech32 identifier from either a direct
/// `npub1`/`nprofile1`/`note1`/`nevent1`/`naddr1`, a `nostr:` URI, or a pasted web URL.
pub fn extract_nip19_bech32(input: &str) -> Option<String> {
    if let Some((bech32, _)) = try_parse_public_nip19(input) {
        return Some(bech32);
    }
    extract_nip19_from_url(input).map(|(bech32, _)| bech32)
}

/// Parse a direct single-token NIP-05 internet identifier (`user@domain.tld` or
/// `@domain.tld`, normalized to `_@domain.tld`). Returns `(name, domain, display_address)`.
pub fn parse_direct_nip05(input: &str) -> Option<(String, String, String)> {
    let trimmed = input.trim();
    if trimmed.is_empty()
        || trimmed.chars().any(char::is_whitespace)
        || trimmed.contains(':')
        || trimmed.contains('/')
        || trimmed.contains('?')
        || trimmed.contains('#')
    {
        return None;
    }
    let (raw_name, raw_domain) = trimmed.split_once('@')?;
    if raw_domain.contains('@') || !raw_domain.contains('.') {
        return None;
    }
    let domain = raw_domain.to_ascii_lowercase();
    let tld = domain.rsplit('.').next()?;
    if tld.len() < 2 || !tld.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    let name = if raw_name.is_empty() { "_" } else { raw_name };
    let candidate = format!("{name}@{domain}");
    let parsed = Nip05Address::parse(&candidate).ok()?;
    let display = if raw_name.is_empty() {
        format!("@{}", parsed.domain())
    } else {
        format!("{}@{}", parsed.name(), parsed.domain())
    };
    Some((
        parsed.name().to_string(),
        parsed.domain().to_string(),
        display,
    ))
}

/// Returns `true` when `input` should resolve immediately (`0ms` debounce) —
/// direct NIP-19, 64-hex event/pubkey ID, or URL-embedded NIP-19 entity.
pub fn is_instant_lookup(input: &str) -> bool {
    matches!(
        detect_search_type(input),
        SearchType::ProfileLookup { .. }
            | SearchType::NoteLookup { .. }
            | SearchType::AddressLookup { .. }
            | SearchType::HexLookup { .. }
    )
}

pub fn detect_search_type(input: &str) -> SearchType {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return SearchType::FullText(Box::default());
    }

    let normalized = trimmed
        .strip_prefix("nostr:")
        .or_else(|| trimmed.strip_prefix("NOSTR:"))
        .unwrap_or(trimmed);

    if let Ok(nip19) = Nip19::from_bech32(normalized)
        && let Some(st) = nip19_to_search_type(nip19)
    {
        return st;
    }

    if let Some((_, nip19)) = extract_nip19_from_url(trimmed)
        && let Some(st) = nip19_to_search_type(nip19)
    {
        return st;
    }

    if let Ok(event_id) = EventId::from_hex(normalized) {
        let pubkey = PublicKey::from_slice(event_id.as_bytes())
            .ok()
            .filter(|pk| pk.xonly().is_ok());
        return SearchType::HexLookup { event_id, pubkey };
    }

    if let Some((name, domain, address)) = parse_direct_nip05(trimmed) {
        return SearchType::Nip05Lookup {
            name,
            domain,
            address,
        };
    }

    if let Some(tag) = normalized.strip_prefix('#')
        && !tag.is_empty()
        && !tag.contains(' ')
        && !tag.contains(':')
    {
        return SearchType::Hashtag(tag.to_lowercase());
    }

    SearchType::FullText(Box::new(parse_query(trimmed)))
}

#[derive(Clone, Copy, Debug)]
enum LastTextOperand {
    FreeTerm(usize),
    ExactPhrase(usize),
    OrGroup(usize),
}

fn parse_nip73_operator(token: &str) -> Option<ExternalContentId> {
    // Case-insensitive prefixes for NIP-73 external scopes.
    let lower = token.to_ascii_lowercase();
    if lower.starts_with("site:") {
        let raw = token[5..].trim();
        if raw.is_empty() {
            return None;
        }
        let candidate = if raw.contains("://") {
            raw.to_string()
        } else {
            format!("https://{raw}")
        };
        let mut parsed = Url::parse(&candidate).ok()?;
        if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
            return None;
        }
        parsed.set_fragment(None);
        return Some(ExternalContentId::Url(parsed));
    }
    if lower.starts_with("isbn:") {
        let cleaned: String = token[5..]
            .chars()
            .filter(|c| !matches!(c, '-' | ' '))
            .collect();
        if cleaned.is_empty() {
            return None;
        }
        return ExternalContentId::from_str(&format!("isbn:{cleaned}")).ok();
    }
    if lower.starts_with("doi:") {
        let val = token[4..].trim().to_ascii_lowercase();
        if val.is_empty() {
            return None;
        }
        return ExternalContentId::from_str(&format!("doi:{val}")).ok();
    }
    if lower.starts_with("geo:") {
        let val = token[4..].trim().to_ascii_lowercase();
        if val.is_empty() {
            return None;
        }
        return ExternalContentId::from_str(&format!("geo:{val}")).ok();
    }
    if lower.starts_with("isan:") {
        let val = token[5..].trim();
        if val.is_empty() {
            return None;
        }
        return ExternalContentId::from_str(&format!("isan:{val}")).ok();
    }
    if lower.starts_with("podcast:item:guid:") {
        let val = token[18..].trim();
        if val.is_empty() {
            return None;
        }
        return ExternalContentId::from_str(&format!("podcast:item:guid:{val}")).ok();
    }
    if lower.starts_with("podcast:publisher:guid:") {
        let val = token[23..].trim();
        if val.is_empty() {
            return None;
        }
        return ExternalContentId::from_str(&format!("podcast:publisher:guid:{val}")).ok();
    }
    if lower.starts_with("podcast:guid:") {
        let val = token[13..].trim();
        if val.is_empty() {
            return None;
        }
        return ExternalContentId::from_str(&format!("podcast:guid:{val}")).ok();
    }
    None
}

fn push_text_operand(
    result: &mut ParsedSearchQuery,
    value: String,
    quoted: bool,
    pending_or: &mut bool,
    last_text: &mut Option<LastTextOperand>,
) {
    if *pending_or {
        *pending_or = false;
        if let Some(prev) = *last_text {
            match prev {
                LastTextOperand::OrGroup(idx) => {
                    if let Some(group) = result.or_groups.get_mut(idx)
                        && !group.iter().any(|existing| existing.eq_ignore_ascii_case(&value))
                    {
                        group.push(value.clone());
                    }
                    if !result.text.is_empty() {
                        result.text.push_str(" OR ");
                    }
                    result.text.push_str(&value);
                    return;
                }
                LastTextOperand::FreeTerm(idx) => {
                    if idx < result.free_terms.len() {
                        let first = result.free_terms.remove(idx);
                        let group_idx = result.or_groups.len();
                        result.or_groups.push(vec![first, value.clone()]);
                        *last_text = Some(LastTextOperand::OrGroup(group_idx));
                        if !result.text.is_empty() {
                            result.text.push_str(" OR ");
                        }
                        result.text.push_str(&value);
                        return;
                    }
                }
                LastTextOperand::ExactPhrase(idx) => {
                    if idx < result.exact_phrases.len() {
                        let first = result.exact_phrases.remove(idx);
                        let group_idx = result.or_groups.len();
                        result.or_groups.push(vec![first, value.clone()]);
                        *last_text = Some(LastTextOperand::OrGroup(group_idx));
                        if !result.text.is_empty() {
                            result.text.push_str(" OR ");
                        }
                        result.text.push_str(&value);
                        return;
                    }
                }
            }
        }
    }

    if quoted {
        let idx = result.exact_phrases.len();
        result.exact_phrases.push(value.clone());
        *last_text = Some(LastTextOperand::ExactPhrase(idx));
    } else {
        let idx = result.free_terms.len();
        result.free_terms.push(value.clone());
        *last_text = Some(LastTextOperand::FreeTerm(idx));
    }
    if !result.text.is_empty() {
        result.text.push(' ');
    }
    result.text.push_str(&value);
}

pub fn parse_query(input: &str) -> ParsedSearchQuery {
    let mut result = ParsedSearchQuery {
        raw: input.to_string(),
        ..Default::default()
    };

    let tokens = tokenize(input);
    let mut pending_or = false;
    let mut last_text: Option<LastTextOperand> = None;

    for tok in tokens {
        let token = tok.value.as_str();

        if tok.quoted {
            if let Some(neg) = token.strip_prefix('-')
                && !neg.is_empty()
            {
                pending_or = false;
                last_text = None;
                result.exclude_terms.push(neg.to_lowercase());
                continue;
            }
            if !token.is_empty() {
                push_text_operand(
                    &mut result,
                    token.to_string(),
                    true,
                    &mut pending_or,
                    &mut last_text,
                );
            }
            continue;
        }

        if token == "OR" && last_text.is_some() && !pending_or {
            pending_or = true;
            continue;
        }

        if token.starts_with('-') && token.len() > 1 {
            pending_or = false;
            last_text = None;
            result.exclude_terms.push(token[1..].to_lowercase());
            continue;
        }

        if token.starts_with('#') && token.len() > 1 {
            pending_or = false;
            last_text = None;
            result.hashtags.push(token[1..].to_lowercase());
            continue;
        }

        if let Some(value) = token.strip_prefix("from:") {
            pending_or = false;
            last_text = None;
            if let Ok(pk) = PublicKey::from_hex(value) {
                result.authors.push(pk);
            } else if let Ok(nip19) = Nip19::from_bech32(value) {
                match nip19 {
                    Nip19::Pubkey(pk) => result.authors.push(pk),
                    Nip19::Profile(p) => result.authors.push(p.public_key),
                    _ => result.author_names.push(value.to_string()),
                }
            } else if !value.is_empty() {
                result.author_names.push(value.to_string());
            }
            continue;
        }

        if let Some(value) = token.strip_prefix("to:") {
            pending_or = false;
            last_text = None;
            if !value.is_empty() {
                if let Ok(pk) = PublicKey::from_hex(value) {
                    let hex = pk.to_hex();
                    if !result.to_pubkeys.contains(&pk) {
                        result.to_pubkeys.push(pk);
                    }
                    result.to_mentions.push(hex);
                } else if let Ok(nip19) = Nip19::from_bech32(value) {
                    match nip19 {
                        Nip19::Pubkey(pk) => {
                            let hex = pk.to_hex();
                            if !result.to_pubkeys.contains(&pk) {
                                result.to_pubkeys.push(pk);
                            }
                            result.to_mentions.push(hex);
                        }
                        Nip19::Profile(p) => {
                            let hex = p.public_key.to_hex();
                            if !result.to_pubkeys.contains(&p.public_key) {
                                result.to_pubkeys.push(p.public_key);
                            }
                            result.to_mentions.push(hex);
                        }
                        _ => result.to_mentions.push(value.to_string()),
                    }
                } else {
                    result.to_mentions.push(value.to_string());
                }
            }
            continue;
        }

        if let Some(value) = token.strip_prefix("label:") {
            pending_or = false;
            last_text = None;
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                result.labels.push(trimmed.to_string());
            }
            continue;
        }

        if let Some(value) = token.strip_prefix("L:") {
            pending_or = false;
            last_text = None;
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                result.label_namespaces.push(trimmed.to_string());
            }
            continue;
        }

        if let Some(value) = token.strip_prefix("group:") {
            pending_or = false;
            last_text = None;
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                result.groups.push(trimmed.to_string());
            }
            continue;
        }

        if let Some(value) = token.strip_prefix("kind:") {
            pending_or = false;
            last_text = None;
            match value.to_ascii_lowercase().as_str() {
                "reply" | "replies" => {
                    if !result.pseudo_kinds.contains(&PseudoKind::Reply) {
                        result.pseudo_kinds.push(PseudoKind::Reply);
                    }
                }
                "media" => {
                    if !result.pseudo_kinds.contains(&PseudoKind::Media) {
                        result.pseudo_kinds.push(PseudoKind::Media);
                    }
                }
                _ => {
                    if let Some(kind) = resolve_kind(value) {
                        result.kinds.push(kind);
                    } else if let Ok(k) = value.parse::<u16>() {
                        result.kinds.push(Kind::from(k));
                    }
                }
            }
            continue;
        }

        if let Some(value) = token.strip_prefix("since:") {
            pending_or = false;
            last_text = None;
            if let Some(ts) = parse_time_value(value) {
                result.since = Some(ts);
            }
            continue;
        }

        if let Some(value) = token.strip_prefix("until:") {
            pending_or = false;
            last_text = None;
            if let Some(ts) = parse_time_value(value) {
                result.until = Some(ts);
            }
            continue;
        }

        if let Some(value) = token
            .strip_prefix("lang:")
            .or_else(|| token.strip_prefix("language:"))
        {
            pending_or = false;
            last_text = None;
            if !value.is_empty() {
                result.language = Some(value.to_lowercase());
            }
            continue;
        }

        if let Some(value) = token.strip_prefix("domain:") {
            pending_or = false;
            last_text = None;
            if !value.is_empty() {
                result.domain = Some(value.to_lowercase());
            }
            continue;
        }

        if let Some(ext) = parse_nip73_operator(token) {
            pending_or = false;
            last_text = None;
            if !result.external_ids.contains(&ext) {
                result.external_ids.push(ext);
            }
            continue;
        }

        if let Some(value) = token.strip_prefix("observer:") {
            pending_or = false;
            last_text = None;
            if let Ok(pk) = PublicKey::from_hex(value) {
                result.observer = Some(pk.to_hex());
                continue;
            } else if let Ok(nip19) = Nip19::from_bech32(value) {
                match nip19 {
                    Nip19::Pubkey(pk) => {
                        result.observer = Some(pk.to_hex());
                        continue;
                    }
                    Nip19::Profile(p) => {
                        result.observer = Some(p.public_key.to_hex());
                        continue;
                    }
                    _ => {}
                }
            }
        }

        if let Some(value) = token.strip_prefix("sort:") {
            pending_or = false;
            last_text = None;
            match value.to_ascii_lowercase().as_str() {
                "rank" => {
                    result.sort = Some(WotSort::Rank);
                    continue;
                }
                "recent" => {
                    result.sort = Some(WotSort::Recent);
                    continue;
                }
                _ => {}
            }
        }

        if let Some(value) = token.strip_prefix("filter:rank:gte:")
            && let Ok(min_rank) = value.parse::<u32>()
        {
            pending_or = false;
            last_text = None;
            result.min_rank = Some(min_rank);
            continue;
        }

        if token.eq_ignore_ascii_case("include:spam") {
            pending_or = false;
            last_text = None;
            result.include_spam = true;
            continue;
        }

        push_text_operand(
            &mut result,
            token.to_string(),
            false,
            &mut pending_or,
            &mut last_text,
        );
    }

    result
}

struct Token {
    value: String,
    quoted: bool,
}

fn tokenize(input: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut negated_quote = false;
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        let c = chars[i];
        if c == '"' {
            if in_quotes {
                if !current.is_empty() {
                    let value = if negated_quote {
                        format!("-{current}")
                    } else {
                        current.clone()
                    };
                    tokens.push(Token {
                        value,
                        quoted: true,
                    });
                    current.clear();
                }
                in_quotes = false;
                negated_quote = false;
            } else {
                if current == "-" {
                    negated_quote = true;
                    current.clear();
                } else if !current.is_empty() {
                    tokens.push(Token {
                        value: current.clone(),
                        quoted: false,
                    });
                    current.clear();
                }
                in_quotes = true;
            }
            i += 1;
            continue;
        }
        if c.is_whitespace() && !in_quotes {
            if !current.is_empty() {
                tokens.push(Token {
                    value: current.clone(),
                    quoted: false,
                });
                current.clear();
            }
            i += 1;
            continue;
        }
        current.push(c);
        i += 1;
    }
    if !current.is_empty() {
        let value = if negated_quote {
            format!("-{current}")
        } else {
            current
        };
        tokens.push(Token {
            value,
            quoted: in_quotes,
        });
    }
    tokens
}

fn resolve_kind(name: &str) -> Option<Kind> {
    match name.to_lowercase().as_str() {
        "note" | "text" | "post" | "1" => Some(Kind::TextNote),
        "article" | "longform" | "30023" => Some(Kind::LongFormTextNote),
        "photo" | "image" | "20" => Some(Kind::Custom(20)),
        "video" | "21" => Some(Kind::Custom(21)),
        "repost" | "6" => Some(Kind::Repost),
        "reaction" | "7" => Some(Kind::Reaction),
        "metadata" | "0" => Some(Kind::Metadata),
        "channel" | "40" => Some(Kind::ChannelCreation),
        _ => None,
    }
}

fn parse_time_value(input: &str) -> Option<Timestamp> {
    if let Some(ts) = parse_relative_time(input) {
        return Some(ts);
    }
    parse_date(input)
}

fn parse_relative_time(input: &str) -> Option<Timestamp> {
    let input_lower = input.to_lowercase();
    let now_secs = nostrblue_platform::timestamp::now_secs();

    let (num_str, multiplier) = if input_lower.ends_with('h') {
        (&input_lower[..input_lower.len() - 1], 3600u64)
    } else if input_lower.ends_with('d') {
        (&input_lower[..input_lower.len() - 1], 86400u64)
    } else if input_lower.ends_with('w') {
        (&input_lower[..input_lower.len() - 1], 604800u64)
    } else if input_lower.ends_with('m') {
        (&input_lower[..input_lower.len() - 1], 60u64)
    } else if input_lower.ends_with('y') {
        (&input_lower[..input_lower.len() - 1], 31536000u64)
    } else {
        return None;
    };

    let num: u64 = num_str.parse().ok()?;
    let delta = num.checked_mul(multiplier)?;
    Some(Timestamp::from(now_secs.saturating_sub(delta)))
}

fn days_in_month(year: u32, month: u32) -> u32 {
    let is_leap = (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400);
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => if is_leap { 29 } else { 28 },
        _ => 0,
    }
}

fn parse_date(input: &str) -> Option<Timestamp> {
    let parts: Vec<&str> = input.split('-').collect();
    match parts.len() {
        1 => {
            let year: u32 = parts[0].parse().ok()?;
            if !(2000..=2100).contains(&year) {
                return None;
            }
            naive_datetime_to_timestamp(year, 1, 1, 0, 0, 0)
        }
        2 => {
            let year: u32 = parts[0].parse().ok()?;
            let month: u32 = parts[1].parse().ok()?;
            if !(2000..=2100).contains(&year) || !(1..=12).contains(&month) {
                return None;
            }
            naive_datetime_to_timestamp(year, month, 1, 0, 0, 0)
        }
        3 => {
            let year: u32 = parts[0].parse().ok()?;
            let month: u32 = parts[1].parse().ok()?;
            let day: u32 = parts[2].parse().ok()?;
            if !(2000..=2100).contains(&year)
                || !(1..=12).contains(&month)
                || day == 0
                || day > days_in_month(year, month)
            {
                return None;
            }
            naive_datetime_to_timestamp(year, month, day, 0, 0, 0)
        }
        _ => None,
    }
}

fn naive_datetime_to_timestamp(
    year: u32,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
) -> Option<Timestamp> {
    if year < 1970 || !(1..=12).contains(&month) || day == 0 || day > days_in_month(year, month) {
        return None;
    }
    let days = [
        0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334, 365,
    ];
    let y = (year as u64).checked_sub(1970)?;
    let leap_years = (y + 1) / 4 - (y + 69) / 100 + (y + 369) / 400;
    let is_leap = (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400);
    let day_of_year = days
        .get(month.saturating_sub(1) as usize)
        .copied()
        .unwrap_or(0)
        + day
        + if is_leap && month > 2 { 1 } else { 0 };
    let total_days = y
        .checked_mul(365)?
        .checked_add(leap_years)?
        .checked_add(day_of_year as u64)?
        .checked_sub(1)?;
    let total_secs = total_days
        .checked_mul(86400)?
        .checked_add((hour as u64).checked_mul(3600)?)?
        .checked_add((minute as u64).checked_mul(60)?)?
        .checked_add(second as u64)?;
    Some(Timestamp::from(total_secs))
}

/// Format a single OR alternative for NIP-50 search strings (quoting multi-word phrases).
fn format_or_alt(alt: &str) -> String {
    let clean = alt.replace('"', "");
    if clean.chars().any(char::is_whitespace) {
        format!("\"{clean}\"")
    } else {
        clean
    }
}

/// Format the NIP-50 `Filter::search` string for `dialect`.
pub fn format_search_string(query: &ParsedSearchQuery, dialect: &SearchRelayDialect) -> String {
    match dialect {
        SearchRelayDialect::StandardNip50 => {
            let mut parts: Vec<String> = Vec::new();
            let trimmed = query.text.trim();
            if !trimmed.is_empty() {
                parts.push(trimmed.to_string());
            }
            if let Some(lang) = &query.language {
                parts.push(format!("language:{lang}"));
            }
            if let Some(domain) = &query.domain {
                parts.push(format!("domain:{domain}"));
            }
            parts.join(" ")
        }
        SearchRelayDialect::BrainstormWot {
            observer_hex,
            sort,
            min_rank,
            include_spam,
        } => {
            let mut parts: Vec<String> = Vec::new();
            if query.free_terms.is_empty()
                && query.exact_phrases.is_empty()
                && query.or_groups.is_empty()
            {
                let trimmed = query.text.trim();
                if !trimmed.is_empty() {
                    parts.push(trimmed.to_string());
                }
            } else {
                for term in &query.free_terms {
                    if !term.is_empty() {
                        parts.push(term.clone());
                    }
                }
                for phrase in &query.exact_phrases {
                    let clean = phrase.replace('"', "");
                    if !clean.is_empty() {
                        parts.push(format!("\"{clean}\""));
                    }
                }
                for group in &query.or_groups {
                    let formatted: Vec<String> = group
                        .iter()
                        .map(|alt| format_or_alt(alt))
                        .filter(|s| !s.is_empty())
                        .collect();
                    if !formatted.is_empty() {
                        parts.push(formatted.join(" OR "));
                    }
                }
            }
            for ex in &query.exclude_terms {
                let clean = ex.replace('"', "");
                if clean.is_empty() {
                    continue;
                }
                if clean.chars().any(char::is_whitespace) {
                    parts.push(format!("-\"{clean}\""));
                } else {
                    parts.push(format!("-{clean}"));
                }
            }
            if let Some(lang) = &query.language {
                parts.push(format!("language:{lang}"));
            }
            if let Some(domain) = &query.domain {
                parts.push(format!("domain:{domain}"));
            }
            let effective_observer = query
                .observer
                .as_deref()
                .or(observer_hex.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(obs) = effective_observer {
                parts.push(format!("observer:{obs}"));
            }
            let effective_include_spam = query.include_spam || *include_spam;
            if effective_include_spam {
                parts.push("include:spam".to_string());
            }
            let effective_sort = query.sort.unwrap_or(*sort);
            parts.push(
                match effective_sort {
                    WotSort::Rank => "sort:rank",
                    WotSort::Recent => "sort:recent",
                }
                .to_string(),
            );
            if !effective_include_spam
                && let Some(min) = query.min_rank.or(*min_rank)
            {
                parts.push(format!("filter:rank:gte:{min}"));
            }
            parts.join(" ")
        }
    }
}

/// Format a NIP-50 profile (kind-0) search string for a Brainstorm WoT relay.
pub fn format_profile_wot_search_query(
    query: &str,
    observer_hex: Option<&str>,
    include_spam: bool,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    let trimmed = query.trim();
    if !trimmed.is_empty() {
        parts.push(trimmed.to_string());
    }
    if let Some(obs) = observer_hex.map(str::trim).filter(|s| !s.is_empty()) {
        parts.push(format!("observer:{obs}"));
    }
    if include_spam {
        parts.push("include:spam".to_string());
    }
    parts.push("sort:rank".to_string());
    parts.join(" ")
}

/// Returns `true` when `query` carries at least one searchable term or structural predicate.
pub fn has_query_predicates(query: &ParsedSearchQuery) -> bool {
    !query.text.trim().is_empty()
        || !query.free_terms.is_empty()
        || !query.exact_phrases.is_empty()
        || !query.or_groups.is_empty()
        || !query.hashtags.is_empty()
        || !query.authors.is_empty()
        || !query.author_names.is_empty()
        || !query.to_mentions.is_empty()
        || !query.to_pubkeys.is_empty()
        || !query.kinds.is_empty()
        || !query.pseudo_kinds.is_empty()
        || !query.labels.is_empty()
        || !query.label_namespaces.is_empty()
        || !query.groups.is_empty()
        || !query.external_ids.is_empty()
        || query.since.is_some()
        || query.until.is_some()
}

/// Build relay `Filter`s for a parsed query using standard NIP-50 formatting.
///
/// `default_kinds` supplies the search-tab's kind scope (Posts/Articles/
/// Photos/Videos); it is only used when the query itself has no `kind:`
/// operators. `None` falls back to the built-in multi-group defaults.
pub fn build_search_filters(
    query: &ParsedSearchQuery,
    limit: usize,
    default_kinds: Option<Vec<Kind>>,
) -> Vec<Filter> {
    build_search_filters_for_dialect(query, limit, default_kinds, &SearchRelayDialect::StandardNip50)
}

/// Build relay `Filter`s for a parsed query tailored to a specific relay dialect.
pub fn build_search_filters_for_dialect(
    query: &ParsedSearchQuery,
    limit: usize,
    default_kinds: Option<Vec<Kind>>,
    dialect: &SearchRelayDialect,
) -> Vec<Filter> {
    if !has_query_predicates(query) {
        return vec![];
    }

    let search_string = format_search_string(query, dialect);

    let kind_groups: Vec<Vec<Kind>> = if !query.kinds.is_empty() {
        vec![query.kinds.clone()]
    } else if query.pseudo_kinds.contains(&PseudoKind::Media)
        && (default_kinds.is_none() || default_kinds.as_deref() == Some(&[Kind::TextNote]))
    {
        vec![vec![
            Kind::TextNote,
            Kind::Custom(20),
            Kind::Custom(21),
            Kind::Custom(22),
        ]]
    } else {
        match default_kinds {
            Some(kinds) => vec![kinds],
            None => vec![
                vec![Kind::TextNote, Kind::Repost, Kind::GenericRepost],
                vec![Kind::LongFormTextNote],
                vec![Kind::Custom(20), Kind::Custom(21), Kind::Custom(22)],
            ],
        }
    };

    let mut exact_i_tags: Vec<String> = Vec::new();
    let mut needs_web_k_tag = false;
    for ext in &query.external_ids {
        match ext {
            ExternalContentId::Url(url) => {
                if url.path() != "/" || url.query().is_some() {
                    let s = url.as_str().to_string();
                    let trimmed = s.trim_end_matches('/').to_string();
                    exact_i_tags.push(s);
                    if !trimmed.is_empty() && !exact_i_tags.contains(&trimmed) {
                        exact_i_tags.push(trimmed);
                    }
                } else {
                    needs_web_k_tag = true;
                }
            }
            other => {
                exact_i_tags.push(other.to_string());
            }
        }
    }

    let mut filters = Vec::new();
    for kinds in kind_groups {
        let mut filter = Filter::new();

        filter = filter.kinds(kinds);

        if !search_string.is_empty() {
            filter = filter.search(&search_string);
        }

        if !query.authors.is_empty() {
            filter = filter.authors(query.authors.iter().cloned());
        }

        if !query.to_pubkeys.is_empty() {
            filter = filter.pubkeys(query.to_pubkeys.iter().copied());
        }

        if !query.hashtags.is_empty() {
            filter = filter.hashtags(query.hashtags.iter().map(|s| s.as_str()));
        }

        if !query.labels.is_empty() {
            filter = filter.custom_tags(
                SingleLetterTag::LOWERCASE_L,
                query.labels.iter().cloned(),
            );
        }

        if !query.label_namespaces.is_empty() {
            filter = filter.custom_tags(
                SingleLetterTag::UPPERCASE_L,
                query.label_namespaces.iter().cloned(),
            );
        }

        if !query.groups.is_empty() {
            filter = filter.custom_tags(
                SingleLetterTag::LOWERCASE_H,
                query.groups.iter().cloned(),
            );
        }

        if !exact_i_tags.is_empty() {
            filter = filter.custom_tags(SingleLetterTag::LOWERCASE_I, exact_i_tags.iter().cloned());
        } else if needs_web_k_tag {
            filter = filter.custom_tag(SingleLetterTag::LOWERCASE_K, "web");
        }

        if let Some(since) = query.since {
            filter = filter.since(since);
        }
        if let Some(until) = query.until {
            filter = filter.until(until);
        }

        filter = filter.limit(limit);
        filters.push(filter);
    }

    filters
}

/// Interactive chip representing one parsed operator/predicate in a raw search query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemovableQueryChip {
    /// Stable display label (e.g. `from:npub1…`, `since:7d`, `site:example.com`, `bitcoin OR nostr`).
    pub label: String,
    /// Indices in `tokenize(raw_query)` removed when the user dismisses this chip.
    pub token_indices: Vec<usize>,
    /// True when the chip indicates a warning (e.g. unresolved `from:` author).
    pub is_warning: bool,
}

fn format_short_id(val: &str) -> String {
    if val.len() > 16 && (val.starts_with("npub1") || val.starts_with("nprofile1") || val.len() == 64)
    {
        format!("{}…", nostrblue_protocol::format::safe_slice(val, 12))
    } else {
        val.to_string()
    }
}

fn serialize_token(tok: &Token) -> String {
    if tok.quoted {
        if let Some(neg) = tok.value.strip_prefix('-') {
            format!("-\"{neg}\"")
        } else {
            format!("\"{}\"", tok.value)
        }
    } else {
        tok.value.clone()
    }
}

/// Extract interactive removable filter chips for every operator, quoted phrase,
/// exclusion, and `OR` group in `raw_query`.
pub fn extract_removable_chips(
    raw_query: &str,
    unknown_authors: &[String],
) -> Vec<RemovableQueryChip> {
    let tokens = tokenize(raw_query);
    let mut chips: Vec<RemovableQueryChip> = Vec::new();
    let mut i = 0usize;

    while i < tokens.len() {
        let tok = &tokens[i];
        let val = tok.value.as_str();

        // Detect an `OR` chain starting at a text/quoted token: `A OR B (OR C)*`
        let is_text_operand = |t: &Token| -> bool {
            if t.quoted {
                !t.value.starts_with('-')
            } else {
                let s = t.value.as_str();
                s != "OR"
                    && !s.starts_with('-')
                    && !s.starts_with('#')
                    && !s.starts_with("from:")
                    && !s.starts_with("to:")
                    && !s.starts_with("kind:")
                    && !s.starts_with("since:")
                    && !s.starts_with("until:")
                    && !s.starts_with("label:")
                    && !s.starts_with("L:")
                    && !s.starts_with("group:")
                    && !s.starts_with("lang:")
                    && !s.starts_with("language:")
                    && !s.starts_with("domain:")
                    && !s.starts_with("observer:")
                    && !s.starts_with("sort:")
                    && !s.starts_with("filter:rank:gte:")
                    && !s.eq_ignore_ascii_case("include:spam")
                    && parse_nip73_operator(s).is_none()
            }
        };

        if is_text_operand(tok)
            && i + 2 < tokens.len()
            && !tokens[i + 1].quoted
            && tokens[i + 1].value == "OR"
            && is_text_operand(&tokens[i + 2])
        {
            let mut indices = vec![i];
            let mut alts = vec![serialize_token(tok)];
            let mut j = i;
            while j + 2 < tokens.len()
                && !tokens[j + 1].quoted
                && tokens[j + 1].value == "OR"
                && is_text_operand(&tokens[j + 2])
            {
                indices.push(j + 1);
                indices.push(j + 2);
                alts.push(serialize_token(&tokens[j + 2]));
                j += 2;
            }
            chips.push(RemovableQueryChip {
                label: alts.join(" OR "),
                token_indices: indices,
                is_warning: false,
            });
            i = j + 1;
            continue;
        }

        if tok.quoted {
            if let Some(neg) = val.strip_prefix('-')
                && !neg.is_empty()
            {
                chips.push(RemovableQueryChip {
                    label: format!("-\"{neg}\""),
                    token_indices: vec![i],
                    is_warning: false,
                });
            } else if !val.is_empty() {
                chips.push(RemovableQueryChip {
                    label: format!("\"{val}\""),
                    token_indices: vec![i],
                    is_warning: false,
                });
            }
            i += 1;
            continue;
        }

        if let Some(ex) = val.strip_prefix('-')
            && !ex.is_empty()
        {
            chips.push(RemovableQueryChip {
                label: format!("-{ex}"),
                token_indices: vec![i],
                is_warning: false,
            });
        } else if let Some(tag) = val.strip_prefix('#')
            && !tag.is_empty()
        {
            chips.push(RemovableQueryChip {
                label: format!("#{}", tag.to_lowercase()),
                token_indices: vec![i],
                is_warning: false,
            });
        } else if let Some(author) = val.strip_prefix("from:")
            && !author.is_empty()
        {
            let is_unknown = unknown_authors.iter().any(|u| u == author);
            chips.push(RemovableQueryChip {
                label: if is_unknown {
                    format!("unknown author: {author}")
                } else {
                    format!("from:{}", format_short_id(author))
                },
                token_indices: vec![i],
                is_warning: is_unknown,
            });
        } else if let Some(mention) = val.strip_prefix("to:")
            && !mention.is_empty()
        {
            chips.push(RemovableQueryChip {
                label: format!("to:{}", format_short_id(mention)),
                token_indices: vec![i],
                is_warning: false,
            });
        } else if let Some(kind_val) = val.strip_prefix("kind:")
            && !kind_val.is_empty()
        {
            chips.push(RemovableQueryChip {
                label: format!("kind:{}", kind_val.to_ascii_lowercase()),
                token_indices: vec![i],
                is_warning: false,
            });
        } else if let Some(since_val) = val.strip_prefix("since:")
            && parse_time_value(since_val).is_some()
        {
            chips.push(RemovableQueryChip {
                label: format!("since:{since_val}"),
                token_indices: vec![i],
                is_warning: false,
            });
        } else if let Some(until_val) = val.strip_prefix("until:")
            && parse_time_value(until_val).is_some()
        {
            chips.push(RemovableQueryChip {
                label: format!("until:{until_val}"),
                token_indices: vec![i],
                is_warning: false,
            });
        } else if let Some(lbl) = val.strip_prefix("label:")
            && !lbl.is_empty()
        {
            chips.push(RemovableQueryChip {
                label: format!("label:{lbl}"),
                token_indices: vec![i],
                is_warning: false,
            });
        } else if let Some(ns) = val.strip_prefix("L:")
            && !ns.is_empty()
        {
            chips.push(RemovableQueryChip {
                label: format!("L:{ns}"),
                token_indices: vec![i],
                is_warning: false,
            });
        } else if let Some(grp) = val.strip_prefix("group:")
            && !grp.is_empty()
        {
            chips.push(RemovableQueryChip {
                label: format!("group:{grp}"),
                token_indices: vec![i],
                is_warning: false,
            });
        } else if parse_nip73_operator(val).is_some() {
            chips.push(RemovableQueryChip {
                label: val.to_string(),
                token_indices: vec![i],
                is_warning: false,
            });
        } else if let Some(lang) = val
            .strip_prefix("lang:")
            .or_else(|| val.strip_prefix("language:"))
            && !lang.is_empty()
        {
            chips.push(RemovableQueryChip {
                label: format!("lang:{}", lang.to_lowercase()),
                token_indices: vec![i],
                is_warning: false,
            });
        } else if let Some(dom) = val.strip_prefix("domain:")
            && !dom.is_empty()
        {
            chips.push(RemovableQueryChip {
                label: format!("domain:{}", dom.to_lowercase()),
                token_indices: vec![i],
                is_warning: false,
            });
        } else if let Some(obs) = val.strip_prefix("observer:")
            && !obs.is_empty()
        {
            chips.push(RemovableQueryChip {
                label: format!("observer:{}", format_short_id(obs)),
                token_indices: vec![i],
                is_warning: false,
            });
        } else if let Some(sort_val) = val.strip_prefix("sort:")
            && matches!(sort_val.to_ascii_lowercase().as_str(), "rank" | "recent")
        {
            chips.push(RemovableQueryChip {
                label: format!("sort:{}", sort_val.to_ascii_lowercase()),
                token_indices: vec![i],
                is_warning: false,
            });
        } else if let Some(min) = val.strip_prefix("filter:rank:gte:")
            && min.parse::<u32>().is_ok()
        {
            chips.push(RemovableQueryChip {
                label: format!("filter:rank:gte:{min}"),
                token_indices: vec![i],
                is_warning: false,
            });
        } else if val.eq_ignore_ascii_case("include:spam") {
            chips.push(RemovableQueryChip {
                label: "include:spam".to_string(),
                token_indices: vec![i],
                is_warning: false,
            });
        }

        i += 1;
    }

    chips
}

/// Remove the tokens at `indices` from `raw_query` and re-serialize cleanly.
pub fn remove_chip_tokens(raw_query: &str, indices: &[usize]) -> String {
    let tokens = tokenize(raw_query);
    let mut kept: Vec<String> = Vec::with_capacity(tokens.len());
    for (idx, tok) in tokens.iter().enumerate() {
        if indices.contains(&idx) {
            continue;
        }
        kept.push(serialize_token(tok));
    }
    // Trim any dangling leading/trailing "OR".
    while kept.first().map(String::as_str) == Some("OR") {
        kept.remove(0);
    }
    while kept.last().map(String::as_str) == Some("OR") {
        kept.pop();
    }
    kept.join(" ")
}

/// Replace (or clear, when `replacement` is `None`) all unquoted operator tokens
/// starting with any prefix in `prefixes` (e.g. `&["since:", "until:"]`).
pub fn set_or_replace_operator(
    raw_query: &str,
    prefixes: &[&str],
    replacement: Option<&str>,
) -> String {
    let tokens = tokenize(raw_query);
    let mut kept: Vec<String> = Vec::with_capacity(tokens.len() + 1);
    for tok in &tokens {
        if !tok.quoted {
            let lower = tok.value.to_ascii_lowercase();
            if prefixes
                .iter()
                .any(|p| lower.starts_with(&p.to_ascii_lowercase()))
            {
                continue;
            }
        }
        kept.push(serialize_token(tok));
    }
    if let Some(rep) = replacement.map(str::trim).filter(|s| !s.is_empty()) {
        kept.push(rep.to_string());
    }
    kept.join(" ")
}

/// Return the active raw value of the first unquoted operator matching `prefix` (e.g. `"since:"`).
pub fn active_operator_value(raw_query: &str, prefix: &str) -> Option<String> {
    let prefix_lower = prefix.to_ascii_lowercase();
    for tok in tokenize(raw_query) {
        if !tok.quoted && tok.value.to_ascii_lowercase().starts_with(&prefix_lower) {
            let val = &tok.value[prefix.len()..];
            if !val.is_empty() {
                return Some(val.to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_detect_npub() {
        let keys = Keys::generate();
        let npub = keys.public_key().to_bech32().unwrap();
        match detect_search_type(&npub) {
            SearchType::ProfileLookup { pubkey, .. } => {
                assert_eq!(pubkey, keys.public_key());
            }
            _ => panic!("Expected ProfileLookup"),
        }
    }

    #[test]
    fn test_detect_hashtag() {
        match detect_search_type("#nostr") {
            SearchType::Hashtag(tag) => assert_eq!(tag, "nostr"),
            _ => panic!("Expected Hashtag"),
        }
    }

    #[test]
    fn test_detect_free_text() {
        match detect_search_type("hello world") {
            SearchType::FullText(q) => {
                assert_eq!(q.text, "hello world");
            }
            _ => panic!("Expected FullText"),
        }
    }

    #[test]
    fn test_parse_kind_operator() {
        let q = parse_query("kind:note hello");
        assert_eq!(q.kinds, vec![Kind::TextNote]);
        assert_eq!(q.text, "hello");
    }

    #[test]
    fn test_parse_since_operator() {
        let q = parse_query("since:7d test");
        assert!(q.since.is_some());
        assert!(q.since.unwrap().as_secs() > 0);
        assert_eq!(q.text, "test");
    }

    #[test]
    fn test_parse_exclude() {
        let q = parse_query("hello -spam");
        assert_eq!(q.text, "hello");
        assert_eq!(q.exclude_terms, vec!["spam"]);
    }

    #[test]
    fn test_parse_hashtag_operator() {
        let q = parse_query("#bitcoin price");
        assert_eq!(q.hashtags, vec!["bitcoin"]);
        assert_eq!(q.text, "price");
    }

    #[test]
    fn test_build_filters() {
        let q = parse_query("kind:note hello");
        let filters = build_search_filters(&q, 50, None);
        assert_eq!(filters.len(), 1);
        assert_eq!(filters[0].kinds, Some(vec![Kind::TextNote].into_iter().collect()));
        assert_eq!(filters[0].search, Some("hello".to_string()));
    }

    #[test]
    fn test_build_filters_default_groups() {
        let q = parse_query("hello");
        let filters = build_search_filters(&q, 50, None);
        assert_eq!(filters.len(), 3);
    }

    #[test]
    fn test_build_filters_tab_kinds() {
        // Tab kinds collapse to a single group when the query has no kind: op
        let q = parse_query("hello");
        let filters = build_search_filters(&q, 50, Some(vec![Kind::TextNote]));
        assert_eq!(filters.len(), 1);
        assert_eq!(
            filters[0].kinds,
            Some(vec![Kind::TextNote].into_iter().collect())
        );

        // Explicit kind: operators win over the tab scope
        let q = parse_query("kind:article hello");
        let filters = build_search_filters(&q, 50, Some(vec![Kind::TextNote]));
        assert_eq!(filters.len(), 1);
        assert_eq!(
            filters[0].kinds,
            Some(vec![Kind::LongFormTextNote].into_iter().collect())
        );
    }

    #[test]
    fn test_relative_time_parsing() {
        let ts = parse_relative_time("1h");
        assert!(ts.is_some());
        let ts = parse_relative_time("7d");
        assert!(ts.is_some());
        let ts = parse_relative_time("30m");
        assert!(ts.is_some());
        let ts = parse_relative_time("1y");
        assert!(ts.is_some());
    }

    #[test]
    fn test_date_parsing() {
        let ts = parse_date("2025-01");
        assert!(ts.is_some());
        let ts = parse_date("2025-06-15");
        assert!(ts.is_some());
        let ts = parse_date("2024");
        assert!(ts.is_some());
    }

    #[test]
    fn test_quoted_strings() {
        let q = parse_query("\"exact phrase\" hello");
        assert!(q.text.contains("exact phrase"));
        assert_eq!(q.exact_phrases, vec!["exact phrase"]);
        assert_eq!(q.free_terms, vec!["hello"]);
    }

    #[test]
    fn test_dialect_brainstorm_vs_standard_nip50() {
        let obs = "be7bf5de068c1d842ed34a7c270507ec940f5ea51671cfd062a95e9d09420d0a";
        let q = parse_query("\"lightning network\" nostr -spam lang:en");

        let std_filters = build_search_filters_for_dialect(
            &q,
            25,
            Some(vec![Kind::TextNote]),
            &SearchRelayDialect::StandardNip50,
        );
        let std_search = std_filters[0].search.as_deref().unwrap();
        assert_eq!(std_search, "lightning network nostr language:en");
        assert!(!std_search.contains("observer:"));
        assert!(!std_search.contains("sort:"));
        assert!(!std_search.contains("-spam"));

        let wot_filters = build_search_filters_for_dialect(
            &q,
            25,
            Some(vec![Kind::TextNote]),
            &SearchRelayDialect::BrainstormWot {
                observer_hex: Some(obs.to_string()),
                sort: WotSort::Rank,
                min_rank: Some(20),
                include_spam: false,
            },
        );
        let wot_search = wot_filters[0].search.as_deref().unwrap();
        assert!(wot_search.contains("\"lightning network\""));
        assert!(wot_search.contains("nostr"));
        assert!(wot_search.contains("-spam"));
        assert!(wot_search.contains("language:en"));
        assert!(wot_search.contains(&format!("observer:{obs}")));
        assert!(wot_search.contains("sort:rank"));
        assert!(wot_search.contains("filter:rank:gte:20"));
    }

    #[test]
    fn test_parse_explicit_wot_tokens() {
        let keys = Keys::generate();
        let npub = keys.public_key().to_bech32().unwrap();
        let q = parse_query(&format!(
            "bitcoin observer:{npub} sort:recent filter:rank:gte:50 include:spam"
        ));
        assert_eq!(q.observer.as_deref(), Some(keys.public_key().to_hex().as_str()));
        assert_eq!(q.sort, Some(WotSort::Recent));
        assert_eq!(q.min_rank, Some(50));
        assert!(q.include_spam);
        assert_eq!(q.text, "bitcoin");

        // When include:spam is active, filter:rank:gte is omitted from Brainstorm query.
        let filters = build_search_filters_for_dialect(
            &q,
            10,
            Some(vec![Kind::TextNote]),
            &SearchRelayDialect::BrainstormWot {
                observer_hex: Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into()),
                sort: WotSort::Rank,
                min_rank: None,
                include_spam: false,
            },
        );
        let s = filters[0].search.as_deref().unwrap();
        assert!(s.contains(&format!("observer:{}", keys.public_key().to_hex())));
        assert!(s.contains("sort:recent"));
        assert!(s.contains("include:spam"));
        assert!(!s.contains("filter:rank:gte:"));
    }

    #[test]
    fn test_language_operator() {
        let q = parse_query("lang:en hello");
        assert_eq!(q.language, Some("en".to_string()));
        assert_eq!(q.text, "hello");
    }

    #[test]
    fn test_domain_operator() {
        let q = parse_query("domain:example.com hello");
        assert_eq!(q.domain, Some("example.com".to_string()));
        assert_eq!(q.text, "hello");
    }

    #[test]
    fn test_detect_note_id() {
        let event_id = EventId::from_hex("0000000000000000000000000000000000000000000000000000000000000001").unwrap();
        let nevent = Nip19Event::new(event_id);
        let bech32 = Nip19::Event(nevent).to_bech32().unwrap();
        match detect_search_type(&bech32) {
            SearchType::NoteLookup { .. } => {}
            other => panic!("Expected NoteLookup, got {:?}", other),
        }
    }

    #[test]
    fn test_detect_raw_64_hex_returns_hex_lookup() {
        // Valid secp256k1 x-coordinate (from a generated keypair): both event_id and pubkey set.
        let keys = Keys::generate();
        let pk_hex = keys.public_key().to_hex();
        match detect_search_type(&pk_hex) {
            SearchType::HexLookup { event_id, pubkey } => {
                assert_eq!(event_id.to_hex(), pk_hex);
                assert_eq!(pubkey, Some(keys.public_key()));
            }
            other => panic!("Expected HexLookup for valid-curve hex, got {:?}", other),
        }

        // Field value >= secp256k1 prime p (all 0xff bytes): valid event ID, NOT a valid pubkey.
        let non_curve_hex = "ff".repeat(32);
        match detect_search_type(&non_curve_hex) {
            SearchType::HexLookup { event_id, pubkey } => {
                assert_eq!(event_id.to_hex(), non_curve_hex);
                assert_eq!(pubkey, None);
            }
            other => panic!("Expected HexLookup with pubkey=None, got {:?}", other),
        }
    }

    #[test]
    fn test_parse_or_groups_and_mixed_and_terms() {
        let q = parse_query("bitcoin OR lightning wallet");
        assert_eq!(q.or_groups, vec![vec!["bitcoin".to_string(), "lightning".to_string()]]);
        assert_eq!(q.free_terms, vec!["wallet".to_string()]);

        let q3 = parse_query("bitcoin OR lightning OR cashu");
        assert_eq!(
            q3.or_groups,
            vec![vec![
                "bitcoin".to_string(),
                "lightning".to_string(),
                "cashu".to_string()
            ]]
        );
        assert!(q3.free_terms.is_empty());

        let q_phrase = parse_query("\"lightning network\" OR cashu -spam");
        assert_eq!(
            q_phrase.or_groups,
            vec![vec!["lightning network".to_string(), "cashu".to_string()]]
        );
        assert_eq!(q_phrase.exclude_terms, vec!["spam".to_string()]);

        // Lowercase "or" stays a normal free term
        let q_lower = parse_query("this or that");
        assert!(q_lower.or_groups.is_empty());
        assert_eq!(q_lower.free_terms, vec!["this", "or", "that"]);
    }

    #[test]
    fn test_or_does_not_bind_across_filter_operators() {
        let q_from = parse_query("bitcoin from:alice OR bob");
        assert!(
            q_from.or_groups.is_empty(),
            "OR must not bind across from: operator: {:?}",
            q_from.or_groups
        );
        assert_eq!(q_from.author_names, vec!["alice".to_string()]);
        assert!(q_from.free_terms.contains(&"bitcoin".to_string()));
        assert!(q_from.free_terms.contains(&"bob".to_string()));

        let q_tag = parse_query("bitcoin #nostr OR lightning");
        assert!(
            q_tag.or_groups.is_empty(),
            "OR must not bind across #hashtag operator: {:?}",
            q_tag.or_groups
        );
        assert_eq!(q_tag.hashtags, vec!["nostr".to_string()]);
        assert!(q_tag.free_terms.contains(&"bitcoin".to_string()));
        assert!(q_tag.free_terms.contains(&"lightning".to_string()));

        let q_neg_quoted = parse_query("bitcoin -\"spam phrase\" OR lightning");
        assert!(
            q_neg_quoted.or_groups.is_empty(),
            "OR must not bind across negated quoted term: {:?}",
            q_neg_quoted.or_groups
        );
        assert_eq!(q_neg_quoted.exclude_terms, vec!["spam phrase".to_string()]);

        let q_after_group = parse_query("bitcoin OR lightning from:alice OR cashu");
        assert_eq!(
            q_after_group.or_groups,
            vec![vec!["bitcoin".to_string(), "lightning".to_string()]],
            "OR after filter operator must not extend a prior OR group"
        );
        assert_eq!(q_after_group.author_names, vec!["alice".to_string()]);
        assert!(q_after_group.free_terms.contains(&"cashu".to_string()));
    }

    #[test]
    fn test_parse_to_label_group_and_pseudo_kinds() {
        let keys = Keys::generate();
        let npub = keys.public_key().to_bech32().unwrap();
        let pk_hex = keys.public_key().to_hex();

        let q = parse_query(&format!(
            "to:{npub} to:alice@example.com label:rust L:iso-639-1 group:devs kind:reply kind:media"
        ));
        assert_eq!(q.to_pubkeys, vec![keys.public_key()]);
        assert_eq!(q.to_mentions, vec![pk_hex.clone(), "alice@example.com".to_string()]);
        assert_eq!(q.labels, vec!["rust".to_string()]);
        assert_eq!(q.label_namespaces, vec!["iso-639-1".to_string()]);
        assert_eq!(q.groups, vec!["devs".to_string()]);
        assert_eq!(q.pseudo_kinds, vec![PseudoKind::Reply, PseudoKind::Media]);

        let filters = build_search_filters(&q, 30, Some(vec![Kind::TextNote]));
        assert_eq!(filters.len(), 1);
        let f = &filters[0];
        assert!(f
            .generic_tags
            .get(&SingleLetterTag::LOWERCASE_P)
            .is_some_and(|s| s.contains(&pk_hex)));
        assert!(f
            .generic_tags
            .get(&SingleLetterTag::LOWERCASE_L)
            .is_some_and(|s| s.contains("rust")));
        assert!(f
            .generic_tags
            .get(&SingleLetterTag::UPPERCASE_L)
            .is_some_and(|s| s.contains("iso-639-1")));
        assert!(f
            .generic_tags
            .get(&SingleLetterTag::LOWERCASE_H)
            .is_some_and(|s| s.contains("devs")));
    }

    #[test]
    fn test_parse_nip73_external_scopes() {
        let q = parse_query(
            "site:example.com/post#top isbn:978-0-7653-8203-0 doi:10.1000/ABC geo:U4PRUYD isan:0000-0000-401A podcast:guid:feed-123",
        );
        assert_eq!(
            q.external_ids,
            vec![
                ExternalContentId::Url(Url::parse("https://example.com/post").unwrap()),
                ExternalContentId::Book("9780765382030".to_string()),
                ExternalContentId::Paper("10.1000/abc".to_string()),
                ExternalContentId::Geohash("u4pruyd".to_string()),
                ExternalContentId::Movie("0000-0000-401A".to_string()),
                ExternalContentId::PodcastFeed("feed-123".to_string()),
            ]
        );
        assert!(q.free_terms.is_empty());

        let filters = build_search_filters(&q, 20, Some(vec![Kind::TextNote]));
        assert_eq!(filters.len(), 1);
        let i_tags = filters[0]
            .generic_tags
            .get(&SingleLetterTag::LOWERCASE_I)
            .expect("NIP-73 #i filter tags expected");
        assert!(i_tags.contains("https://example.com/post"));
        assert!(i_tags.contains("isbn:9780765382030"));
        assert!(i_tags.contains("doi:10.1000/abc"));
        assert!(i_tags.contains("geo:u4pruyd"));
        assert!(i_tags.contains("isan:0000-0000-401A"));
        assert!(i_tags.contains("podcast:guid:feed-123"));
    }

    #[test]
    fn test_extract_nip19_from_pasted_urls() {
        let keys = Keys::generate();
        let npub = keys.public_key().to_bech32().unwrap();
        let url_npub = format!("https://nostr.blue/{npub}");
        match detect_search_type(&url_npub) {
            SearchType::ProfileLookup { pubkey, .. } => assert_eq!(pubkey, keys.public_key()),
            other => panic!("Expected ProfileLookup from URL, got {other:?}"),
        }
        assert_eq!(extract_nip19_bech32(&url_npub).as_deref(), Some(npub.as_str()));
        assert!(is_instant_lookup(&url_npub));

        let event_id = EventId::from_hex(
            "0000000000000000000000000000000000000000000000000000000000000002",
        )
        .unwrap();
        let nevent = Nip19::Event(Nip19Event::new(event_id)).to_bech32().unwrap();
        let url_nevent = format!("https://gateway.example/e/{nevent}?ref=share");
        match detect_search_type(&url_nevent) {
            SearchType::NoteLookup { event_id: eid, .. } => assert_eq!(eid, event_id),
            other => panic!("Expected NoteLookup from URL, got {other:?}"),
        }

        let coord = Coordinate::new(Kind::LongFormTextNote, keys.public_key()).identifier("hello");
        let naddr = Nip19::Coordinate(Nip19Coordinate::new(coord.clone(), []))
            .to_bech32()
            .unwrap();
        let url_naddr = format!("https://nostr.blue/a/{naddr}");
        match detect_search_type(&url_naddr) {
            SearchType::AddressLookup { coordinate, .. } => assert_eq!(coordinate, coord),
            other => panic!("Expected AddressLookup from URL, got {other:?}"),
        }
        assert_eq!(extract_nip19_bech32(&url_naddr).as_deref(), Some(naddr.as_str()));

        // Never extract secret keys (nsec1) from URLs!
        let nsec = keys.secret_key().to_bech32().unwrap();
        assert!(extract_nip19_from_url(&format!("https://nostr.blue/{nsec}")).is_none());
    }

    #[test]
    fn test_direct_nip05_detection() {
        match detect_search_type("alice@example.com") {
            SearchType::Nip05Lookup {
                name,
                domain,
                address,
            } => {
                assert_eq!(name, "alice");
                assert_eq!(domain, "example.com");
                assert_eq!(address, "alice@example.com");
            }
            other => panic!("Expected Nip05Lookup, got {other:?}"),
        }
        assert!(!is_instant_lookup("alice@example.com"));

        match detect_search_type("@nostr.blue") {
            SearchType::Nip05Lookup {
                name,
                domain,
                address,
            } => {
                assert_eq!(name, "_");
                assert_eq!(domain, "nostr.blue");
                assert_eq!(address, "@nostr.blue");
            }
            other => panic!("Expected Nip05Lookup for @domain, got {other:?}"),
        }

        // Bare mentions, operators, IPs, and multi-word queries are NOT direct NIP-05 lookups
        assert!(parse_direct_nip05("@alice").is_none());
        assert!(parse_direct_nip05("from:alice@example.com").is_none());
        assert!(parse_direct_nip05("alice@127.0.0.1").is_none());
        assert!(parse_direct_nip05("alice@example.com:8443").is_none());
        assert!(parse_direct_nip05("alice@example.com hello").is_none());
    }

    #[test]
    fn test_removable_chips_and_operator_replacement() {
        let raw = "from:alice kind:media since:7d \"exact phrase\" bitcoin OR nostr -art";
        let chips = extract_removable_chips(raw, &[]);
        let labels: Vec<&str> = chips.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(
            labels,
            vec![
                "from:alice",
                "kind:media",
                "since:7d",
                "\"exact phrase\"",
                "bitcoin OR nostr",
                "-art",
            ]
        );

        // Removing the OR chip removes all 3 tokens (`bitcoin`, `OR`, `nostr`)
        let or_chip = chips.iter().find(|c| c.label == "bitcoin OR nostr").unwrap();
        let after_remove = remove_chip_tokens(raw, &or_chip.token_indices);
        assert_eq!(after_remove, "from:alice kind:media since:7d \"exact phrase\" -art");

        // Replacing since:7d with since:30d
        let updated = set_or_replace_operator(raw, &["since:", "until:"], Some("since:30d"));
        assert!(updated.contains("since:30d"));
        assert!(!updated.contains("since:7d"));
        assert_eq!(active_operator_value(&updated, "since:").as_deref(), Some("30d"));

        // Clearing since:
        let cleared = set_or_replace_operator(&updated, &["since:", "until:"], None);
        assert!(active_operator_value(&cleared, "since:").is_none());
    }
}
