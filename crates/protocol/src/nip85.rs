//! NIP-85 Trusted Assertions (`10040`, `30382`, `30383`, `30384`, `30385`).
//!
//! Pure parsers and builders for user-declared trusted assertion providers
//! (`kind 10040`) and signed assertion events for users (`30382`), events
//! (`30383`), addresses (`30384`), and external identifiers (`30385`).

use nostr::event::{Event, Tag};
use nostr::key::PublicKey;

/// NIP-85 user-declared trusted assertion service provider list (replaceable).
pub const KIND_TRUSTED_PROVIDERS: u16 = 10040;
/// NIP-85 User Assertion (addressable, `d` = target hex pubkey).
pub const KIND_USER_ASSERTION: u16 = 30382;
/// NIP-85 Event Assertion (addressable, `d` = target hex event id).
pub const KIND_EVENT_ASSERTION: u16 = 30383;
/// NIP-85 Address Assertion (addressable, `d` = target `kind:pubkey:d`).
pub const KIND_ADDRESS_ASSERTION: u16 = 30384;
/// NIP-85 External Identifier Assertion (addressable, `d` = NIP-73 `i` tag value).
pub const KIND_EXTERNAL_ASSERTION: u16 = 30385;

/// A single `<kind>:<tag>` service provider declaration from kind `10040`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrustedProvider {
    pub assertion_kind: u16,
    pub metric_tag: String,
    pub provider_pubkey: String,
    pub relay_hint: Option<String>,
}

/// Parsed kind `30382` User Trusted Assertion.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UserAssertion {
    pub target_pubkey: String,
    pub provider_pubkey: String,
    /// Normalized 0..=100 trust/rank score if provided.
    pub rank: Option<u8>,
    pub followers: Option<u64>,
    pub first_created_at: Option<u64>,
    pub post_cnt: Option<u64>,
    pub reply_cnt: Option<u64>,
    pub reactions_cnt: Option<u64>,
    pub zap_amt_recd: Option<u64>,
    pub zap_amt_sent: Option<u64>,
    pub reports_cnt_recd: Option<u64>,
    pub topics: Vec<String>,
    pub created_at: u64,
}

/// Parsed kind `30383` Event Trusted Assertion.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EventAssertion {
    pub target_event_id: String,
    pub provider_pubkey: String,
    pub rank: Option<u8>,
    pub comment_cnt: Option<u64>,
    pub quote_cnt: Option<u64>,
    pub repost_cnt: Option<u64>,
    pub reaction_cnt: Option<u64>,
    pub zap_cnt: Option<u64>,
    pub zap_amount: Option<u64>,
    pub created_at: u64,
}

/// Parse a kind `10040` Trusted Assertion Provider list.
pub fn parse_trusted_providers(tags: &[Tag]) -> Vec<TrustedProvider> {
    let mut providers = Vec::new();
    for tag in tags {
        let slice = tag.as_slice();
        let Some(kind_and_tag) = slice.first() else {
            continue;
        };
        let Some((kind_str, metric_tag)) = kind_and_tag.split_once(':') else {
            continue;
        };
        let Ok(assertion_kind) = kind_str.parse::<u16>() else {
            continue;
        };
        if !(KIND_USER_ASSERTION..=KIND_EXTERNAL_ASSERTION).contains(&assertion_kind) {
            continue;
        }
        let metric_tag = metric_tag.trim();
        if metric_tag.is_empty() {
            continue;
        }
        let Some(pk_raw) = slice.get(1) else {
            continue;
        };
        let Ok(pk) = PublicKey::parse(pk_raw.trim()) else {
            continue;
        };
        let relay_hint = slice
            .get(2)
            .map(|r| r.trim().to_string())
            .filter(|r| r.starts_with("wss://") || r.starts_with("ws://"));
        providers.push(TrustedProvider {
            assertion_kind,
            metric_tag: metric_tag.to_string(),
            provider_pubkey: pk.to_hex(),
            relay_hint,
        });
    }
    providers
}

/// Build kind `10040` tags from [`TrustedProvider`] entries.
pub fn build_trusted_provider_tags(providers: &[TrustedProvider]) -> Vec<Tag> {
    providers
        .iter()
        .filter(|p| PublicKey::parse(&p.provider_pubkey).is_ok() && !p.metric_tag.is_empty())
        .map(|p| {
            let mut vals = vec![p.provider_pubkey.clone()];
            if let Some(ref relay) = p.relay_hint {
                vals.push(relay.clone());
            }
            Tag::custom(
                format!("{}:{}", p.assertion_kind, p.metric_tag),
                vals,
            )
        })
        .collect()
}

/// Parse a kind `30382` User Trusted Assertion event.
pub fn parse_user_assertion(event: &Event) -> Option<UserAssertion> {
    if event.kind.as_u16() != KIND_USER_ASSERTION {
        return None;
    }
    let mut out = UserAssertion {
        provider_pubkey: event.pubkey.to_hex(),
        created_at: event.created_at.as_secs(),
        ..Default::default()
    };
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        let Some(k) = slice.first().map(String::as_str) else {
            continue;
        };
        let Some(v) = slice.get(1).map(|s| s.trim()) else {
            continue;
        };
        match k {
            "d" => {
                if let Ok(pk) = PublicKey::parse(v) {
                    out.target_pubkey = pk.to_hex();
                }
            }
            "rank" => {
                out.rank = v.parse::<u64>().ok().map(|r| r.min(100) as u8);
            }
            "followers" => out.followers = v.parse::<u64>().ok(),
            "first_created_at" => out.first_created_at = v.parse::<u64>().ok(),
            "post_cnt" => out.post_cnt = v.parse::<u64>().ok(),
            "reply_cnt" => out.reply_cnt = v.parse::<u64>().ok(),
            "reactions_cnt" => out.reactions_cnt = v.parse::<u64>().ok(),
            "zap_amt_recd" => out.zap_amt_recd = v.parse::<u64>().ok(),
            "zap_amt_sent" => out.zap_amt_sent = v.parse::<u64>().ok(),
            "reports_cnt_recd" => out.reports_cnt_recd = v.parse::<u64>().ok(),
            "t" if !v.is_empty() => out.topics.push(v.to_string()),
            _ => {}
        }
    }
    (!out.target_pubkey.is_empty()).then_some(out)
}

/// Parse a kind `30383` Event Trusted Assertion event.
pub fn parse_event_assertion(event: &Event) -> Option<EventAssertion> {
    if event.kind.as_u16() != KIND_EVENT_ASSERTION {
        return None;
    }
    let mut out = EventAssertion {
        provider_pubkey: event.pubkey.to_hex(),
        created_at: event.created_at.as_secs(),
        ..Default::default()
    };
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        let Some(k) = slice.first().map(String::as_str) else {
            continue;
        };
        let Some(v) = slice.get(1).map(|s| s.trim()) else {
            continue;
        };
        match k {
            "d" if v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit()) => {
                out.target_event_id = v.to_ascii_lowercase();
            }
            "rank" => out.rank = v.parse::<u64>().ok().map(|r| r.min(100) as u8),
            "comment_cnt" => out.comment_cnt = v.parse::<u64>().ok(),
            "quote_cnt" => out.quote_cnt = v.parse::<u64>().ok(),
            "repost_cnt" => out.repost_cnt = v.parse::<u64>().ok(),
            "reaction_cnt" => out.reaction_cnt = v.parse::<u64>().ok(),
            "zap_cnt" => out.zap_cnt = v.parse::<u64>().ok(),
            "zap_amount" => out.zap_amount = v.parse::<u64>().ok(),
            _ => {}
        }
    }
    (!out.target_event_id.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent, Kind};
    use nostr::key::Keys;

    #[test]
    fn parses_and_rebuilds_kind_10040_providers() {
        let provider_pk = Keys::generate().public_key().to_hex();
        let providers = vec![TrustedProvider {
            assertion_kind: KIND_USER_ASSERTION,
            metric_tag: "rank".to_string(),
            provider_pubkey: provider_pk.clone(),
            relay_hint: Some("wss://nip85.example".to_string()),
        }];
        let tags = build_trusted_provider_tags(&providers);
        let parsed = parse_trusted_providers(&tags);
        assert_eq!(parsed, providers);
    }

    #[test]
    fn parses_user_and_event_assertions() {
        let provider = Keys::generate();
        let subject = Keys::generate().public_key().to_hex();
        let ev = EventBuilder::new(Kind::Custom(KIND_USER_ASSERTION), "")
            .tags(vec![
                Tag::identifier(&subject),
                Tag::custom("rank", vec!["87"]),
                Tag::custom("followers", vec!["1420"]),
                Tag::custom("reports_cnt_recd", vec!["0"]),
            ])
            .finalize(&provider)
            .unwrap();
        let parsed = parse_user_assertion(&ev).expect("valid user assertion");
        assert_eq!(parsed.target_pubkey, subject);
        assert_eq!(parsed.rank, Some(87));
        assert_eq!(parsed.followers, Some(1420));
        assert_eq!(parsed.reports_cnt_recd, Some(0));

        let target_eid = "b".repeat(64);
        let e_ev = EventBuilder::new(Kind::Custom(KIND_EVENT_ASSERTION), "")
            .tags(vec![
                Tag::identifier(&target_eid),
                Tag::custom("rank", vec!["64"]),
                Tag::custom("zap_cnt", vec!["12"]),
            ])
            .finalize(&provider)
            .unwrap();
        let parsed_e = parse_event_assertion(&e_ev).expect("valid event assertion");
        assert_eq!(parsed_e.target_event_id, target_eid);
        assert_eq!(parsed_e.rank, Some(64));
        assert_eq!(parsed_e.zap_cnt, Some(12));
    }
}
