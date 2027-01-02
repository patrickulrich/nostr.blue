use nostr::prelude::*;

#[derive(Clone, Debug, PartialEq)]
pub struct ParsedNaddr {
    pub kind: u16,
    pub pubkey: String,
    pub identifier: String,
    pub relay_hints: Vec<String>,
}

/// A public key as a user may write it: hex, `npub1…` or `nprofile1…`,
/// with or without a `nostr:` prefix.
pub fn parse_pubkey(input: &str) -> Option<PublicKey> {
    let normalized = without_nostr_scheme(input);
    if let Ok(nip19) = Nip19::from_bech32(normalized) {
        match nip19 {
            Nip19::Pubkey(pubkey) => return Some(pubkey),
            Nip19::Profile(profile) => return Some(profile.public_key),
            _ => {}
        }
    }
    PublicKey::from_hex(normalized).ok()
}

/// The same key as hex.
pub fn normalize_pubkey(pubkey_str: &str) -> Result<String, String> {
    parse_pubkey(pubkey_str)
        .map(|pubkey| pubkey.to_hex())
        .ok_or_else(|| format!("Invalid pubkey format: {pubkey_str}"))
}

/// An event reference: the id, and what a `nevent` adds about it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedEventId {
    pub event_id: EventId,
    pub author: Option<PublicKey>,
    pub relay_hints: Vec<String>,
}

/// An event id as a user may write it: hex, `note1…` or `nevent1…`, with or
/// without a `nostr:` prefix.
pub fn parse_event_id(input: &str) -> Option<ParsedEventId> {
    let normalized = without_nostr_scheme(input);
    if let Ok(event_id) = EventId::from_hex(normalized) {
        return Some(ParsedEventId {
            event_id,
            author: None,
            relay_hints: vec![],
        });
    }
    match Nip19::from_bech32(normalized).ok()? {
        Nip19::Event(event) => Some(ParsedEventId {
            event_id: event.event_id,
            author: event.author,
            relay_hints: event.relays.iter().map(|r| r.to_string()).collect(),
        }),
        Nip19::EventId(event_id) => Some(ParsedEventId {
            event_id,
            author: None,
            relay_hints: vec![],
        }),
        _ => None,
    }
}

/// `input` trimmed, without a `nostr:` scheme.
fn without_nostr_scheme(input: &str) -> &str {
    let trimmed = input.trim();
    trimmed
        .strip_prefix("nostr:")
        .or_else(|| trimmed.strip_prefix("NOSTR:"))
        .unwrap_or(trimmed)
}

pub fn parse_naddr(naddr: &str) -> Result<ParsedNaddr, String> {
    let cleaned = without_nostr_scheme(naddr);
    if cleaned.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("naddr")) {
        let lower = cleaned.to_ascii_lowercase();
        let nip19 = Nip19::from_bech32(&lower).map_err(|e| format!("Invalid naddr: {}", e))?;
        match nip19 {
            Nip19::Coordinate(coord) => Ok(ParsedNaddr {
                kind: coord.coordinate.kind.as_u16(),
                pubkey: coord.coordinate.public_key.to_hex(),
                identifier: coord.coordinate.identifier,
                relay_hints: coord.relays.iter().map(|r| r.to_string()).collect(),
            }),
            _ => Err("Expected naddr coordinate".to_string()),
        }
    } else {
        let parts: Vec<&str> = cleaned.splitn(3, ':').collect();
        if parts.len() >= 3 {
            let kind = parts[0]
                .parse::<u16>()
                .map_err(|_| format!("Invalid kind: {}", parts[0]))?;
            let pk = PublicKey::from_hex(parts[1])
                .map_err(|_| format!("Invalid pubkey in coordinate: {}", parts[1]))?;
            Ok(ParsedNaddr {
                kind,
                pubkey: pk.to_hex(),
                identifier: parts[2].to_string(),
                relay_hints: vec![],
            })
        } else if parts.len() == 2 {
            Err(format!(
                "Invalid naddr format (missing kind): {}. Expected kind:pubkey:identifier or naddr1...",
                naddr
            ))
        } else {
            Err(format!("Invalid naddr format: {}", naddr))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pubkey_reads_from_hex_npub_or_nprofile() {
        let key = Keys::generate().public_key();
        let hex = key.to_hex();
        assert_eq!(parse_pubkey(&hex), Some(key));
        assert_eq!(parse_pubkey(&key.to_bech32().unwrap()), Some(key));
        assert_eq!(parse_pubkey(&format!(" nostr:{} ", key.to_bech32().unwrap())), Some(key));
        assert_eq!(normalize_pubkey(&key.to_bech32().unwrap()).unwrap(), hex);
        assert_eq!(parse_pubkey("npub1notakey"), None);
        assert_eq!(parse_pubkey("nsec1q..." ), None);
    }

    #[test]
    fn an_event_id_reads_from_hex_note_or_nevent() {
        let id = EventId::from_hex("aa".repeat(32).as_str()).unwrap();
        assert_eq!(parse_event_id(&id.to_hex()).unwrap().event_id, id);
        assert_eq!(parse_event_id(&format!(" nostr:{}", id.to_bech32().unwrap())).unwrap().event_id, id);
        let nevent = nostr::nips::nip19::Nip19Event::new(id)
            .author(Keys::generate().public_key())
            .relays(vec![nostr::types::url::RelayUrl::parse("wss://r.example").unwrap()])
            .to_bech32()
            .unwrap();
        let parsed = parse_event_id(&nevent).unwrap();
        assert_eq!(parsed.event_id, id);
        assert!(parsed.author.is_some());
        assert_eq!(parsed.relay_hints, vec!["wss://r.example".to_string()]);
        assert_eq!(parse_event_id("not an id"), None);
    }

    #[test]
    fn parse_naddr_strips_scheme_normalizes_case_and_validates_pubkey() {
        let pk = Keys::generate().public_key();
        let coord = nostr::nips::nip19::Nip19Coordinate::new(
            Coordinate::new(Kind::LongFormTextNote, pk).identifier("hello-world"),
            vec![],
        );
        let bech32_upper = coord.to_bech32().unwrap().to_ascii_uppercase();
        let parsed = parse_naddr(&format!("  NOSTR:{bech32_upper}  ")).unwrap();
        assert_eq!(parsed.kind, 30023);
        assert_eq!(parsed.pubkey, pk.to_hex());
        assert_eq!(parsed.identifier, "hello-world");

        let raw_upper = format!("30023:{}:my-slug", pk.to_hex().to_ascii_uppercase());
        let parsed_raw = parse_naddr(&raw_upper).unwrap();
        assert_eq!(parsed_raw.pubkey, pk.to_hex());
        assert_eq!(parsed_raw.identifier, "my-slug");

        assert!(parse_naddr("30023:not-a-valid-hex-pubkey:slug").is_err());
        // Multi-byte UTF-8 crossing byte 5 must return Err cleanly without panicking.
        assert!(parse_naddr("🎉🎉").is_err());
    }
}
