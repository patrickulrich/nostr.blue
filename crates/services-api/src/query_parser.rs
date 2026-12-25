use nostr::nips::nip19::Nip19;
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
    Hashtag(String),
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
    pub authors: Vec<PublicKey>,
    pub author_names: Vec<String>,
    pub kinds: Vec<Kind>,
    pub since: Option<Timestamp>,
    pub until: Option<Timestamp>,
    pub hashtags: Vec<String>,
    pub exclude_terms: Vec<String>,
    pub language: Option<String>,
    pub domain: Option<String>,
    pub observer: Option<String>,
    pub sort: Option<WotSort>,
    pub min_rank: Option<u32>,
    pub include_spam: bool,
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

    if let Ok(nip19) = Nip19::from_bech32(normalized) {
        return match nip19 {
            Nip19::Pubkey(pk) => SearchType::ProfileLookup {
                pubkey: pk,
                relays: vec![],
            },
            Nip19::Profile(p) => SearchType::ProfileLookup {
                pubkey: p.public_key,
                relays: p.relays.iter().map(|r| r.to_string()).collect(),
            },
            Nip19::EventId(id) => SearchType::NoteLookup {
                event_id: id,
                author: None,
                relays: vec![],
            },
            Nip19::Event(e) => SearchType::NoteLookup {
                event_id: e.event_id,
                author: e.author,
                relays: e.relays.iter().map(|r| r.to_string()).collect(),
            },
            Nip19::Coordinate(c) => SearchType::AddressLookup {
                coordinate: c.coordinate,
                relays: c.relays.iter().map(|r| r.to_string()).collect(),
            },
            _ => SearchType::FullText(Box::new(parse_query(trimmed))),
        };
    }

    if let Ok(event_id) = EventId::from_hex(normalized) {
        let pubkey = PublicKey::from_slice(event_id.as_bytes())
            .ok()
            .filter(|pk| pk.xonly().is_ok());
        return SearchType::HexLookup { event_id, pubkey };
    }

    if let Some(tag) = normalized.strip_prefix('#')
        && !tag.is_empty() && !tag.contains(' ') && !tag.contains(':') {
            return SearchType::Hashtag(tag.to_lowercase());
        }

    SearchType::FullText(Box::new(parse_query(trimmed)))
}

pub fn parse_query(input: &str) -> ParsedSearchQuery {
    let mut result = ParsedSearchQuery {
        raw: input.to_string(),
        ..Default::default()
    };

    let tokens = tokenize(input);
    for tok in tokens {
        let token = tok.value.as_str();

        if tok.quoted {
            if let Some(neg) = token.strip_prefix('-')
                && !neg.is_empty()
            {
                result.exclude_terms.push(neg.to_lowercase());
                continue;
            }
            if !token.is_empty() {
                result.exact_phrases.push(token.to_string());
                if !result.text.is_empty() {
                    result.text.push(' ');
                }
                result.text.push_str(token);
            }
            continue;
        }

        if token.starts_with('-') && token.len() > 1 {
            result.exclude_terms.push(token[1..].to_lowercase());
            continue;
        }

        if token.starts_with('#') && token.len() > 1 {
            result.hashtags.push(token[1..].to_lowercase());
            continue;
        }

        if let Some(value) = token.strip_prefix("from:") {
            if let Ok(pk) = PublicKey::from_hex(value) {
                result.authors.push(pk);
            } else if let Ok(nip19) = Nip19::from_bech32(value) {
                match nip19 {
                    Nip19::Pubkey(pk) => result.authors.push(pk),
                    Nip19::Profile(p) => result.authors.push(p.public_key),
                    _ => result.author_names.push(value.to_string()),
                }
            } else {
                result.author_names.push(value.to_string());
            }
            continue;
        }

        if let Some(value) = token.strip_prefix("kind:") {
            if let Some(kind) = resolve_kind(value) {
                result.kinds.push(kind);
            } else if let Ok(k) = value.parse::<u16>() {
                result.kinds.push(Kind::from(k));
            }
            continue;
        }

        if let Some(value) = token.strip_prefix("since:") {
            if let Some(ts) = parse_time_value(value) {
                result.since = Some(ts);
            }
            continue;
        }

        if let Some(value) = token.strip_prefix("until:") {
            if let Some(ts) = parse_time_value(value) {
                result.until = Some(ts);
            }
            continue;
        }

        if let Some(value) = token
            .strip_prefix("lang:")
            .or_else(|| token.strip_prefix("language:"))
        {
            if !value.is_empty() {
                result.language = Some(value.to_lowercase());
            }
            continue;
        }

        if let Some(value) = token.strip_prefix("domain:") {
            if !value.is_empty() {
                result.domain = Some(value.to_lowercase());
            }
            continue;
        }

        if let Some(value) = token.strip_prefix("observer:") {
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
            result.min_rank = Some(min_rank);
            continue;
        }

        if token.eq_ignore_ascii_case("include:spam") {
            result.include_spam = true;
            continue;
        }

        result.free_terms.push(token.to_string());
        if !result.text.is_empty() {
            result.text.push(' ');
        }
        result.text.push_str(token);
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
            if query.free_terms.is_empty() && query.exact_phrases.is_empty() {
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
    if query.text.is_empty()
        && query.exact_phrases.is_empty()
        && query.hashtags.is_empty()
        && query.authors.is_empty()
        && query.author_names.is_empty()
        && query.kinds.is_empty()
        && query.since.is_none()
        && query.until.is_none()
    {
        return vec![];
    }

    let search_string = format_search_string(query, dialect);

    let kind_groups: Vec<Vec<Kind>> = if !query.kinds.is_empty() {
        vec![query.kinds.clone()]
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

        if !query.hashtags.is_empty() {
            filter = filter.hashtags(query.hashtags.iter().map(|s| s.as_str()));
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
}
