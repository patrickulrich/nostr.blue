//! NIP-85 Trusted Assertions (`10040`, `30382`, `30383`, `30384`, `30385`)
//! and Trusted Lists Service Provider delegations (`30392..=30395`).
//!
//! Pure parsers and builders for user-declared trusted assertion/list providers
//! (`kind 10040`), lossless kind-`10040` tag merging, and signed assertion
//! events for users (`30382`), events (`30383`), addresses (`30384`), and
//! external identifiers (`30385`).

use nostr::event::{Event, Tag};
use nostr::key::PublicKey;

/// NIP-85 user-declared trusted assertion/list service provider list (replaceable).
pub const KIND_TRUSTED_PROVIDERS: u16 = 10040;
/// NIP-85 User Assertion (addressable, `d` = target hex pubkey).
pub const KIND_USER_ASSERTION: u16 = 30382;
/// NIP-85 Event Assertion (addressable, `d` = target hex event id).
pub const KIND_EVENT_ASSERTION: u16 = 30383;
/// NIP-85 Address Assertion (addressable, `d` = target `kind:pubkey:d`).
pub const KIND_ADDRESS_ASSERTION: u16 = 30384;
/// NIP-85 External Identifier Assertion (addressable, `d` = NIP-73 `i` tag value).
pub const KIND_EXTERNAL_ASSERTION: u16 = 30385;
/// Trusted Lists addressable range (`30392..=30395`).
pub const KIND_TRUSTED_LIST_MIN: u16 = 30392;
pub const KIND_TRUSTED_LIST_MAX: u16 = 30395;

/// A single `<kind>:<tag>` (or bare `<kind>`) service provider declaration from kind `10040`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrustedProvider {
    pub assertion_kind: u16,
    /// Metric/selector after `<kind>:` (e.g. `"rank"`, `"k:1"`), or empty string for bare `<kind>`.
    pub metric_tag: String,
    pub provider_pubkey: String,
    pub relay_hint: Option<String>,
}

/// Typed Trusted Lists service provider delegation parsed from kind `10040`
/// (`30392:k:<assertion_kind>` or bare `30392` wildcard).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrustedListDelegation {
    pub list_kind: u16,
    /// Target assertion kind when scoped via `:k:<kind>`, or `None` for bare `<list_kind>`.
    pub assertion_kind: Option<u16>,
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
#[derive(Clone, Debug, Default, PartialEq)]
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
    /// Normalized `0.0..=1.0` decimal attestation score if provided.
    pub attestation_score: Option<f64>,
    /// Normalized `0.0..=1.0` decimal model confidence if provided.
    pub confidence: Option<f64>,
    pub target_kind: Option<u16>,
    pub created_at: u64,
}

/// Parsed kind `30384` Address Trusted Assertion (`d` = `kind:pubkey:d`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AddressAssertion {
    pub target_address: String,
    pub provider_pubkey: String,
    pub rank: Option<u8>,
    pub comment_cnt: Option<u64>,
    pub quote_cnt: Option<u64>,
    pub repost_cnt: Option<u64>,
    pub reaction_cnt: Option<u64>,
    pub zap_cnt: Option<u64>,
    pub zap_amount: Option<u64>,
    /// Normalized `0.0..=1.0` decimal attestation score if provided.
    pub attestation_score: Option<f64>,
    /// Normalized `0.0..=1.0` decimal model confidence if provided.
    pub confidence: Option<f64>,
    pub target_kind: Option<u16>,
    pub created_at: u64,
}

fn is_supported_provider_kind(kind: u16) -> bool {
    (KIND_USER_ASSERTION..=KIND_EXTERNAL_ASSERTION).contains(&kind)
        || (KIND_TRUSTED_LIST_MIN..=KIND_TRUSTED_LIST_MAX).contains(&kind)
}

/// Parse a kind `10040` Trusted Assertion / Trusted Lists Provider list.
///
/// Accepts both `<kind>:<metric>` (e.g. `30382:rank`, `30392:k:1`) and bare
/// `<kind>` rows for Trusted Lists (`["30392", "<provider_hex>", "<relay>"]`).
pub fn parse_trusted_providers(tags: &[Tag]) -> Vec<TrustedProvider> {
    let mut providers = Vec::new();
    for tag in tags {
        let slice = tag.as_slice();
        let Some(first) = slice.first().map(|s| s.trim()) else {
            continue;
        };
        let (assertion_kind, metric_tag) = if let Some((kind_str, metric)) = first.split_once(':') {
            let Ok(k) = kind_str.parse::<u16>() else {
                continue;
            };
            let m = metric.trim();
            if m.is_empty() {
                continue;
            }
            (k, m.to_string())
        } else if let Ok(k) = first.parse::<u16>() {
            if !(KIND_TRUSTED_LIST_MIN..=KIND_TRUSTED_LIST_MAX).contains(&k) {
                continue;
            }
            (k, String::new())
        } else {
            continue;
        };
        if !is_supported_provider_kind(assertion_kind) {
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
            metric_tag,
            provider_pubkey: pk.to_hex(),
            relay_hint,
        });
    }
    providers
}

/// Parse kind-`10040` rows specifically targeting Trusted Lists (`30392..=30395`),
/// supporting both `30392:k:<assertion_kind>` and bare `30392` wildcard rows.
pub fn parse_trusted_list_delegations(tags: &[Tag]) -> Vec<TrustedListDelegation> {
    parse_trusted_providers(tags)
        .into_iter()
        .filter(|p| (KIND_TRUSTED_LIST_MIN..=KIND_TRUSTED_LIST_MAX).contains(&p.assertion_kind))
        .filter_map(|p| {
            let assertion_kind = if p.metric_tag.is_empty() {
                None
            } else {
                let rest = p.metric_tag.strip_prefix("k:")?;
                Some(rest.parse::<u16>().ok()?)
            };
            Some(TrustedListDelegation {
                list_kind: p.assertion_kind,
                assertion_kind,
                provider_pubkey: p.provider_pubkey,
                relay_hint: p.relay_hint,
            })
        })
        .collect()
}

/// Parse NIP-44 decrypted kind-`10040` private `content` JSON (`Vec<Vec<String>>`)
/// into `Vec<Tag>` so callers can reuse [`parse_trusted_providers`] and
/// [`parse_trusted_list_delegations`] on private rows.
pub fn parse_private_kind_10040_tags(decrypted_content: &str) -> Vec<Tag> {
    let Ok(rows) = serde_json::from_str::<Vec<Vec<String>>>(decrypted_content.trim()) else {
        return Vec::new();
    };
    rows.into_iter()
        .filter(|row| !row.is_empty())
        .filter_map(|row| Tag::parse(row).ok())
        .collect()
}

/// Losslessly merge Trusted Lists provider delegations into an existing kind-`10040`
/// tag list without clobbering unrelated rows (`30382:rank`, `30382:followers`,
/// other providers, `client` tags, etc.).
pub fn merge_kind_10040_tags(
    existing_tags: &[Tag],
    upsert: &[TrustedListDelegation],
    remove: &[TrustedListDelegation],
) -> Vec<Tag> {
    let matches_delegation = |tag: &Tag, d: &TrustedListDelegation| -> bool {
        let slice = tag.as_slice();
        let Some(first) = slice.first().map(|s| s.trim()) else {
            return false;
        };
        let expected_selector = match d.assertion_kind {
            Some(k) => format!("{}:k:{k}", d.list_kind),
            None => d.list_kind.to_string(),
        };
        if first != expected_selector {
            return false;
        }
        slice
            .get(1)
            .and_then(|raw| PublicKey::parse(raw.trim()).ok())
            .is_some_and(|pk| pk.to_hex() == d.provider_pubkey.to_ascii_lowercase())
    };

    let mut out: Vec<Tag> = existing_tags
        .iter()
        .filter(|tag| {
            !remove.iter().any(|r| matches_delegation(tag, r))
                && !upsert.iter().any(|u| matches_delegation(tag, u))
        })
        .cloned()
        .collect();

    for d in upsert {
        if !(KIND_TRUSTED_LIST_MIN..=KIND_TRUSTED_LIST_MAX).contains(&d.list_kind) {
            continue;
        }
        let Ok(pk) = PublicKey::parse(d.provider_pubkey.trim()) else {
            continue;
        };
        let selector = match d.assertion_kind {
            Some(k) => format!("{}:k:{k}", d.list_kind),
            None => d.list_kind.to_string(),
        };
        let mut vals = vec![pk.to_hex()];
        if let Some(ref relay) = d.relay_hint {
            let trimmed = relay.trim();
            if trimmed.starts_with("wss://") || trimmed.starts_with("ws://") {
                vals.push(trimmed.to_string());
            }
        }
        out.push(Tag::custom(selector, vals));
    }
    out
}

/// Build kind `10040` tags from [`TrustedProvider`] entries.
#[cfg(test)]
pub fn build_trusted_provider_tags(providers: &[TrustedProvider]) -> Vec<Tag> {
    providers
        .iter()
        .filter(|p| PublicKey::parse(&p.provider_pubkey).is_ok())
        .filter(|p| {
            !p.metric_tag.is_empty()
                || (KIND_TRUSTED_LIST_MIN..=KIND_TRUSTED_LIST_MAX).contains(&p.assertion_kind)
        })
        .map(|p| {
            let mut vals = vec![p.provider_pubkey.clone()];
            if let Some(ref relay) = p.relay_hint {
                vals.push(relay.clone());
            }
            let selector = if p.metric_tag.is_empty() {
                p.assertion_kind.to_string()
            } else {
                format!("{}:{}", p.assertion_kind, p.metric_tag)
            };
            Tag::custom(selector, vals)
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

/// Parse a finite NIP-85 decimal unit-interval score in `0.0..=1.0`, rejecting
/// `NaN`, infinities, and out-of-range values.
#[cfg(test)]
fn parse_unit_interval_score(raw: &str) -> Option<f64> {
    let val = raw.parse::<f64>().ok()?;
    if !val.is_finite() || !(0.0..=1.0).contains(&val) {
        return None;
    }
    Some(if val == 0.0 { 0.0 } else { val })
}

/// Parse a kind `30383` Event Trusted Assertion event.
#[cfg(test)]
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
            "attestation_score" => {
                out.attestation_score = parse_unit_interval_score(v);
            }
            "confidence" => out.confidence = parse_unit_interval_score(v),
            "k" => out.target_kind = v.parse::<u16>().ok(),
            _ => {}
        }
    }
    (!out.target_event_id.is_empty()).then_some(out)
}

/// Parse a kind `30384` Address Trusted Assertion event (`d` = `kind:pubkey:d`).
#[cfg(test)]
pub fn parse_address_assertion(event: &Event) -> Option<AddressAssertion> {
    if event.kind.as_u16() != KIND_ADDRESS_ASSERTION {
        return None;
    }
    let mut out = AddressAssertion {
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
            "d" if v.split(':').count() >= 3 => {
                out.target_address = v.to_string();
            }
            "rank" => out.rank = v.parse::<u64>().ok().map(|r| r.min(100) as u8),
            "comment_cnt" => out.comment_cnt = v.parse::<u64>().ok(),
            "quote_cnt" => out.quote_cnt = v.parse::<u64>().ok(),
            "repost_cnt" => out.repost_cnt = v.parse::<u64>().ok(),
            "reaction_cnt" => out.reaction_cnt = v.parse::<u64>().ok(),
            "zap_cnt" => out.zap_cnt = v.parse::<u64>().ok(),
            "zap_amount" => out.zap_amount = v.parse::<u64>().ok(),
            "attestation_score" => {
                out.attestation_score = parse_unit_interval_score(v);
            }
            "confidence" => out.confidence = parse_unit_interval_score(v),
            "k" => out.target_kind = v.parse::<u16>().ok(),
            _ => {}
        }
    }
    (!out.target_address.is_empty()).then_some(out)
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

    #[test]
    fn kind_10040_supports_trusted_lists_bare_and_scoped_and_lossless_merge() {
        let p_brainstorm = Keys::generate().public_key().to_hex();
        let p_attestr = Keys::generate().public_key().to_hex();
        let existing = vec![
            Tag::custom("30382:rank", vec![p_brainstorm.clone(), "wss://scores.brainstorm.world".into()]),
            Tag::custom("30392", vec![p_attestr.clone(), "wss://relay.attestr.xyz".into()]),
            Tag::parse(["client", "nostr.blue"]).unwrap(),
        ];
        let delegations = parse_trusted_list_delegations(&existing);
        assert_eq!(delegations.len(), 1);
        assert_eq!(delegations[0].list_kind, 30392);
        assert_eq!(delegations[0].assertion_kind, None);
        assert_eq!(delegations[0].provider_pubkey, p_attestr);

        let scoped = TrustedListDelegation {
            list_kind: 30392,
            assertion_kind: Some(1),
            provider_pubkey: p_attestr.clone(),
            relay_hint: Some("wss://relay.attestr.xyz".to_string()),
        };
        let merged = merge_kind_10040_tags(&existing, &[scoped], &[]);
        // Preserves Brainstorm 30382:rank, client tag, bare 30392, AND adds 30392:k:1.
        assert_eq!(merged.len(), 4);
        assert!(merged.iter().any(|t| t.as_slice().first().map(String::as_str) == Some("30382:rank")));
        assert!(merged.iter().any(|t| t.as_slice().first().map(String::as_str) == Some("client")));
        assert!(merged.iter().any(|t| t.as_slice().first().map(String::as_str) == Some("30392:k:1")));
    }

    #[test]
    fn parses_address_assertion_with_attestation_fields() {
        let provider = Keys::generate();
        let addr = format!("30402:{}:item-1", Keys::generate().public_key().to_hex());
        let ev = EventBuilder::new(Kind::Custom(KIND_ADDRESS_ASSERTION), "")
            .tags(vec![
                Tag::identifier(&addr),
                Tag::custom("attestation_score", vec!["0.95"]),
                Tag::custom("confidence", vec!["0.88"]),
                Tag::custom("k", vec!["30402"]),
            ])
            .finalize(&provider)
            .unwrap();
        let parsed = parse_address_assertion(&ev).expect("valid 30384");
        assert_eq!(parsed.target_address, addr);
        assert_eq!(parsed.attestation_score, Some(0.95));
        assert_eq!(parsed.confidence, Some(0.88));
        assert_eq!(parsed.target_kind, Some(30402));
    }

    #[test]
    fn parses_event_assertion_decimal_scores_and_rejects_invalid_values() {
        let provider = Keys::generate();
        let target_eid = "c".repeat(64);
        let valid_ev = EventBuilder::new(Kind::Custom(KIND_EVENT_ASSERTION), "")
            .tags(vec![
                Tag::identifier(&target_eid),
                Tag::custom("rank", vec!["87"]),
                Tag::custom("attestation_score", vec!["0.91"]),
                Tag::custom("confidence", vec!["0.82"]),
                Tag::custom("k", vec!["1"]),
            ])
            .finalize(&provider)
            .unwrap();
        let parsed = parse_event_assertion(&valid_ev).expect("valid 30383");
        assert_eq!(parsed.rank, Some(87));
        assert_eq!(parsed.attestation_score, Some(0.91));
        assert_eq!(parsed.confidence, Some(0.82));
        assert_eq!(parsed.target_kind, Some(1));

        // Boundary values 0.0 and 1.0 are accepted.
        let bounds_ev = EventBuilder::new(Kind::Custom(KIND_EVENT_ASSERTION), "")
            .tags(vec![
                Tag::identifier(&target_eid),
                Tag::custom("attestation_score", vec!["0"]),
                Tag::custom("confidence", vec!["1.0"]),
            ])
            .finalize(&provider)
            .unwrap();
        let parsed_bounds = parse_event_assertion(&bounds_ev).expect("valid boundary 30383");
        assert_eq!(parsed_bounds.attestation_score, Some(0.0));
        assert_eq!(parsed_bounds.confidence, Some(1.0));

        // NaN, infinities, negative values, and > 1.0 values must be rejected.
        for bad in ["NaN", "inf", "-inf", "Infinity", "-0.01", "1.01", "92", "abc"] {
            let bad_ev = EventBuilder::new(Kind::Custom(KIND_EVENT_ASSERTION), "")
                .tags(vec![
                    Tag::identifier(&target_eid),
                    Tag::custom("attestation_score", vec![bad]),
                    Tag::custom("confidence", vec![bad]),
                ])
                .finalize(&provider)
                .unwrap();
            let parsed_bad = parse_event_assertion(&bad_ev).expect("event still parses");
            assert_eq!(
                parsed_bad.attestation_score, None,
                "attestation_score must reject {bad}"
            );
            assert_eq!(
                parsed_bad.confidence, None,
                "confidence must reject {bad}"
            );

            let addr = format!("30023:{}:claim-1", Keys::generate().public_key().to_hex());
            let bad_addr_ev = EventBuilder::new(Kind::Custom(KIND_ADDRESS_ASSERTION), "")
                .tags(vec![
                    Tag::identifier(&addr),
                    Tag::custom("attestation_score", vec![bad]),
                    Tag::custom("confidence", vec![bad]),
                ])
                .finalize(&provider)
                .unwrap();
            let parsed_bad_addr =
                parse_address_assertion(&bad_addr_ev).expect("address event still parses");
            assert_eq!(
                parsed_bad_addr.attestation_score, None,
                "address attestation_score must reject {bad}"
            );
            assert_eq!(
                parsed_bad_addr.confidence, None,
                "address confidence must reject {bad}"
            );
        }
    }
}
