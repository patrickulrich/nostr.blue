use super::super::*;
use super::attribution::{
    apply_count_for_reference, attribute_referenced_events, record_live_onchain_zap,
    verify_live_bolt12_zap, BchTipAccumulator, Bolt12ZapAccumulator, OnchainZapAccumulator,
    ReferencedEvent, ScrupleTipAccumulator,
};
use super::fetch::enforce_max_total;
use super::local_db::fold_interaction_events;
use super::zap_polls::{
    cache_zap_poll_report, classify_zap_poll_receipts, get_cached_zap_poll_report,
};
use super::*;
use crate::services::payments::lnurl;
use crate::utils::nips::nip57_verify::ZapError;
use nostr::prelude::{Event, EventId, Kind, Timestamp};
use std::collections::{HashMap, HashSet};


/// The coordinate a verified zap is credited to is the one its zap
/// request names — never a tag on the receipt, which anyone may write.
use crate::services::payments::lnurl::LNURL_CACHE_TEST_LOCK as PROVIDER_CACHE_TEST_LOCK;

#[test]
fn a_verified_zap_credits_the_coordinate_its_request_names() {
    let _guard = PROVIDER_CACHE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    use crate::utils::nips::nip57_verify::fixtures::*;
    use lightning_invoice::Currency;
    use nostr::event::FinalizeEvent;
    use nostr::key::Keys;
    use nostr::nips::nip01::Coordinate;
    use nostr_sdk::prelude::{EventBuilder, Kind, Tag};

    clear_seeded();
    let provider = Keys::generate();
    let recipient = Keys::generate();
    let zapper = Keys::generate();
    seed_provider_key(&recipient.public_key(), Some(provider.public_key()));

    let track = Coordinate::new(Kind::Custom(30440), recipient.public_key())
        .identifier("track-a".to_string());
    let request = zap_request_for_coordinate(
        &zapper,
        &recipient.public_key(),
        &track,
        21_000,
    );
    let request_json = request.as_json();
    let bolt11 = invoice(21_000, &request_json, Currency::Bitcoin);
    let receipt = receipt(&provider, &request, Some(bolt11.clone()), Some(request_json.clone()));

    let (verified, coordinate) = verified_zap_for_coordinate(&receipt).unwrap();
    assert_eq!(coordinate, track.to_string());
    assert_eq!(verified.amount_msats, 21_000);
    assert_eq!(verified.sender, Some(zapper.public_key()));

    // The same valid receipt, carrying an `a` tag for another track on
    // its own: the credited coordinate does not follow it.
    let other = Coordinate::new(Kind::Custom(30440), recipient.public_key())
        .identifier("track-b".to_string());
    let mislabeled = EventBuilder::new(Kind::ZapReceipt, "")
        .tags(vec![
            Tag::parse(["a", &other.to_string()]).unwrap(),
            Tag::parse(["bolt11", &bolt11]).unwrap(),
            Tag::parse(["description", &request_json]).unwrap(),
        ])
        .finalize(&provider)
        .unwrap();
    assert_eq!(
        verified_zap_for_coordinate(&mislabeled).unwrap().1,
        track.to_string()
    );

    // Not verified — signed by an impostor: nothing is credited.
    let forged = EventBuilder::new(Kind::ZapReceipt, "")
        .tags(vec![
            Tag::parse(["bolt11", &bolt11]).unwrap(),
            Tag::parse(["description", &request_json]).unwrap(),
        ])
        .finalize(&Keys::generate())
        .unwrap();
    assert!(verified_zap_for_coordinate(&forged).is_none());
    clear_seeded();
}

/// T1: `verified_zap_to` accepts a receipt bound to both poll and poll
/// author and rejects one bound to a different author with `TargetMismatch`.
#[test]
fn t1_verified_zap_to_binds_event_and_author() {
    let _guard = PROVIDER_CACHE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    use crate::utils::nips::nip57_verify::fixtures::*;
    use lightning_invoice::Currency;

    let poll_author = Keys::generate();
    let other_author = Keys::generate();
    let provider = Keys::generate();
    let zapper = Keys::generate();
    seed_provider_key(&poll_author.public_key(), Some(provider.public_key()));
    seed_provider_key(&other_author.public_key(), Some(provider.public_key()));

    let poll_event = EventBuilder::new(
        Kind::Custom(crate::utils::nips::zap_poll::KIND_ZAP_POLL),
        "Poll question",
    )
    .tag(Tag::custom("poll_option", ["0", "Yes"]))
    .finalize(&poll_author)
    .unwrap();

    let req = zap_request_for_option(
        &zapper,
        &poll_author.public_key(),
        poll_event.id,
        0,
        21_000,
    );
    let req_json = req.as_json();
    let bolt11 = invoice(21_000, &req_json, Currency::Bitcoin);
    let rcpt = receipt(&provider, &req, Some(bolt11), Some(req_json));

    let ok = verified_zap_to(&rcpt, &poll_event.id, &poll_author.public_key())
        .expect("bound to poll and author");
    assert_eq!(ok.amount_msats, 21_000);

    let mismatch = verified_zap_to(&rcpt, &poll_event.id, &other_author.public_key());
    assert_eq!(mismatch, Err(ZapError::TargetMismatch));
}

/// T2: `classify_zap_poll_receipts` records unresolved provider keys in
/// `pending` and retains them in `PendingZapPollReceipts`; seeding the
/// provider key and calling `reverify` promotes them into `votes`.
#[test]
fn t2_pending_receipts_reverify_after_provider_key_resolves() {
    use crate::utils::nips::nip57_verify::fixtures::*;
    use dioxus::prelude::*;
    use lightning_invoice::Currency;

    let vdom = VirtualDom::new(|| rsx! { div {} });
    let runtime = vdom.runtime();
    let _rt_guard = dioxus::core::RuntimeGuard::new(runtime.clone());
    runtime.in_scope(ScopeId::ROOT, || {
        let poll_author = Keys::generate();
        let provider = Keys::generate();
        let zapper = Keys::generate();
        // Deliberately do NOT seed poll_author's provider key yet.
        let poll_event = EventBuilder::new(
            Kind::Custom(crate::utils::nips::zap_poll::KIND_ZAP_POLL),
            "Pending test",
        )
        .tag(Tag::custom("poll_option", ["1", "Option 1"]))
        .finalize(&poll_author)
        .unwrap();

        let req = zap_request_for_option(
            &zapper,
            &poll_author.public_key(),
            poll_event.id,
            1,
            50_000,
        );
        let req_json = req.as_json();
        let bolt11 = invoice(50_000, &req_json, Currency::Bitcoin);
        let rcpt = receipt(&provider, &req, Some(bolt11), Some(req_json));

        let initial =
            classify_zap_poll_receipts(&poll_event, std::slice::from_ref(&rcpt), false);
        assert!(initial.votes.is_empty());
        assert_eq!(initial.pending, 1);
        assert_eq!(initial.rejected, 0);

        // Now resolve provider key and reverify in memory.
        let _guard = PROVIDER_CACHE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        seed_provider_key(&poll_author.public_key(), Some(provider.public_key()));
        let reverified = initial.pending_receipts.reverify(&poll_event, &initial);
        assert_eq!(reverified.pending, 0);
        assert_eq!(reverified.rejected, 0);
        assert_eq!(reverified.votes.len(), 1);
        assert_eq!(reverified.votes[0].receipt_id, rcpt.id);
        assert_eq!(reverified.votes[0].amount_msats, 50_000);
        assert_eq!(reverified.votes[0].option, 1);
    });
}

/// T3: `classify_zap_poll_receipts` accepts verified receipts with valid
/// `poll_option` and increments `rejected` for missing or non-u32 `poll_option`.
#[test]
fn t3_classify_zap_poll_receipts_option_tag_validation() {
    let _guard = PROVIDER_CACHE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    use crate::utils::nips::nip57_verify::fixtures::*;
    use lightning_invoice::Currency;

    let poll_author = Keys::generate();
    let provider = Keys::generate();
    let zapper = Keys::generate();
    seed_provider_key(&poll_author.public_key(), Some(provider.public_key()));

    let poll_event = EventBuilder::new(
        Kind::Custom(crate::utils::nips::zap_poll::KIND_ZAP_POLL),
        "Option validation",
    )
    .tag(Tag::custom("poll_option", ["0", "Zero"]))
    .finalize(&poll_author)
    .unwrap();

    // 1. Valid poll_option
    let req_ok = zap_request_for_option(
        &zapper,
        &poll_author.public_key(),
        poll_event.id,
        0,
        10_000,
    );
    let rcpt_ok = receipt(
        &provider,
        &req_ok,
        Some(invoice(10_000, &req_ok.as_json(), Currency::Bitcoin)),
        Some(req_ok.as_json()),
    );

    // 2. Missing poll_option
    let req_missing = zap_request(&zapper, &poll_author.public_key(), Some(poll_event.id), 10_000);
    let rcpt_missing = receipt(
        &provider,
        &req_missing,
        Some(invoice(10_000, &req_missing.as_json(), Currency::Bitcoin)),
        Some(req_missing.as_json()),
    );

    // 3. Non-u32 poll_option
    use nostr::event::IntoEventBuilder;
    let relay = nostr::types::url::RelayUrl::parse("wss://relay.example").unwrap();
    let req_bad = nostr::nips::nip57::ZapRequestData::new(poll_author.public_key(), [relay])
        .amount(10_000)
        .event_id(poll_event.id)
        .into_event_builder()
        .tag(Tag::custom("poll_option", ["not-a-u32"]))
        .finalize(&zapper)
        .unwrap();
    let rcpt_bad = receipt(
        &provider,
        &req_bad,
        Some(invoice(10_000, &req_bad.as_json(), Currency::Bitcoin)),
        Some(req_bad.as_json()),
    );

    let report = classify_zap_poll_receipts(
        &poll_event,
        &[rcpt_ok.clone(), rcpt_missing, rcpt_bad],
        false,
    );
    assert_eq!(report.votes.len(), 1);
    assert_eq!(report.votes[0].receipt_id, rcpt_ok.id);
    assert_eq!(report.votes[0].option, 0);
    assert_eq!(report.votes[0].amount_msats, 10_000);
    assert_eq!(report.rejected, 2);
    assert_eq!(report.pending, 0);
}
use nostr::event::{EventBuilder, FinalizeEvent, Tag};
use nostr::key::Keys;

/// The shared burst bounds must stay bounded: a single page must not be
/// able to deliver an unbounded parse+verify burst (200 events max),
/// and the total must not exceed pages × page size (no silent
/// multiplier). If a use case legitimately needs more, raise the consts
/// deliberately — never remove the relationship.
#[test]
fn interaction_backfill_bounds_are_bounded() {
    let (page_limit, max_pages, max_total) = interaction_backfill_limits();
    assert_eq!(page_limit, 200, "per-page burst bound (200/page)");
    assert_eq!(max_pages, 2, "page count bound");
    assert_eq!(max_total, 300, "total burst bound");
    assert!(
        max_total <= page_limit * max_pages,
        "total must not exceed pages × page size"
    );
    assert!(page_limit > 0 && max_pages > 0 && max_total > 0);
}

/// The zap bounds keep the same invariant: bounded pages, bounded
/// total, total ≤ pages × page size.
#[test]
fn zap_backfill_bounds_are_bounded() {
    let (page_limit, max_pages, max_total) = zap_backfill_limits();
    assert!(page_limit > 0 && max_pages > 0 && max_total > 0);
    assert!(
        max_total <= page_limit * max_pages,
        "zap total must not exceed pages × page size"
    );
}

/// `enforce_max_total` trims to the cap and keeps the NEWEST events
/// (covers the loop's post-page truncation, which the consts-only test
/// above cannot).
#[test]
fn enforce_max_total_keeps_newest() {
    let mut map: HashMap<EventId, Event> = HashMap::new();
    for i in 0..5u64 {
        let event = EventBuilder::new(Kind::Reaction, i.to_string().as_str())
            .custom_created_at(Timestamp::from(1_000 + i))
            .finalize(&Keys::generate())
            .unwrap();
        map.insert(event.id, event);
    }
    enforce_max_total(&mut map, 2);
    assert_eq!(map.len(), 2, "must trim to the cap");
    assert!(
        map.values().all(|e| e.created_at.as_secs() >= 1_003),
        "must keep the newest events, got created_at {:?}",
        map.values().map(|e| e.created_at.as_secs()).collect::<Vec<_>>()
    );
}

/// Fixture helpers for `attribute_referenced_events`.
mod attribution {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent, Tag};
    use nostr::key::Keys;

    pub(super) fn anchor() -> (Keys, EventId) {
        let keys = Keys::generate();
        let event = EventBuilder::new(Kind::TextNote, "anchor")
            .finalize(&keys)
            .unwrap();
        (keys, event.id)
    }

    pub(super) fn requested(ids: &[EventId]) -> HashSet<String> {
        ids.iter().map(|id| id.to_hex()).collect()
    }

    pub(super) fn reply(tags: Vec<Tag>) -> Event {
        EventBuilder::new(Kind::TextNote, "reply")
            .tags(tags)
            .custom_created_at(Timestamp::from(1_234))
            .finalize(&Keys::generate())
            .unwrap()
    }

    pub(super) fn e_root(id: EventId) -> Tag {
        Tag::parse(["e", id.to_hex().as_str(), "", "root"]).unwrap()
    }

    pub(super) fn e_reply(id: EventId) -> Tag {
        Tag::parse(["e", id.to_hex().as_str(), "", "reply"]).unwrap()
    }

    pub(super) fn e_mention(id: EventId) -> Tag {
        Tag::parse(["e", id.to_hex().as_str(), "", "mention"]).unwrap()
    }

    pub(super) fn e_positional(id: EventId) -> Tag {
        Tag::parse(["e", id.to_hex().as_str()]).unwrap()
    }

    pub(super) fn q_tag(id: EventId) -> Tag {
        Tag::parse(["q", id.to_hex().as_str()]).unwrap()
    }

    pub(super) fn e_upper(id: EventId) -> Tag {
        Tag::parse(["E", id.to_hex().as_str(), "", "root"]).unwrap()
    }
}

/// A reply with marked root + reply tags attributes to BOTH notes —
/// the multi-id semantics that keep count badges consistent with the
/// rendered thread tree (the old first-tag-only attribution counted
/// such replies toward exactly one note, so badges flickered to 0
/// when the batch landed after an any-tag local count).
#[test]
fn attribution_marks_root_and_reply() {
    let (_, root) = attribution::anchor();
    let (_, parent) = attribution::anchor();
    let event = attribution::reply(vec![
        attribution::e_root(root),
        attribution::e_reply(parent),
    ]);
    let refs = attribute_referenced_events(&event, &attribution::requested(&[root, parent]));
    assert_eq!(
        refs,
        vec![
            ReferencedEvent { id: root, quote: false },
            ReferencedEvent { id: parent, quote: false },
        ]
    );
}

/// Positional (unmarked) e tags attribute as the legacy fallback;
/// mention-marked e tags never attribute — quotes-by-e-tag are not
/// replies, matching the thread-tree builder.
#[test]
fn attribution_excludes_mentions_uses_positional_fallback() {
    let (_, a) = attribution::anchor();
    let (_, quoted) = attribution::anchor();
    let event = attribution::reply(vec![
        attribution::e_mention(quoted),
        attribution::e_positional(a),
    ]);
    let refs = attribute_referenced_events(&event, &attribution::requested(&[a, quoted]));
    assert_eq!(refs, vec![ReferencedEvent { id: a, quote: false }]);
}

/// R4 review: a reply-and-quote of the same anchor (positional `e` +
/// `q` on the same id) matches BOTH the `#e` interaction filter and
/// the `#q` quote filter of the local-DB paint path. The chained fold
/// must dedup by event id — without it the same event counts once per
/// leg and a single quote reports `reposts == 2`.
#[test]
fn fold_dedups_dual_tag_event_across_filter_legs() {
    let (_, anchor) = attribution::anchor();
    let dual = attribution::reply(vec![
        attribution::e_positional(anchor),
        attribution::q_tag(anchor),
    ]);
    let mut result =
        HashMap::from([(anchor.to_hex(), InteractionCounts::default())]);
    fold_interaction_events(
        // Both query legs return the same event.
        vec![dual.clone(), dual],
        &attribution::requested(&[anchor]),
        &mut result,
        None,
        &HashMap::new(),
    );
    let counts = &result[&anchor.to_hex()];
    assert_eq!(counts.reposts, 1, "dual-tag event counts once as a reshare");
    assert_eq!(
        counts.replies, 0,
        "positional e tag is subtracted by the q citation"
    );
}

/// When marked tags exist, positional tags are discarded entirely and
/// mention tags stay excluded (citations are never subtracted
/// from the certain set).
#[test]
fn attribution_certain_set_wins() {
    let (_, root) = attribution::anchor();
    let (_, parent) = attribution::anchor();
    let (_, other) = attribution::anchor();
    let event = attribution::reply(vec![
        attribution::e_root(root),
        attribution::e_reply(parent),
        attribution::e_positional(other),
    ]);
    let refs =
        attribute_referenced_events(&event, &attribution::requested(&[root, parent, other]));
    assert_eq!(
        refs,
        vec![
            ReferencedEvent { id: root, quote: false },
            ReferencedEvent { id: parent, quote: false },
        ]
    );
}

/// A `q`-tag quote attributes to the quoted note as a reshare
/// (`quote: true`), and the q-cited id is subtracted from the
/// positional reply fallback — a note that replies to AND quotes the
/// same note counts once, as a boost.
#[test]
fn attribution_quotes_are_reshares() {
    let (_, quoted) = attribution::anchor();
    let event = attribution::reply(vec![attribution::q_tag(quoted)]);
    let refs = attribute_referenced_events(&event, &attribution::requested(&[quoted]));
    assert_eq!(refs, vec![ReferencedEvent { id: quoted, quote: true }]);
}

#[test]
fn attribution_reply_and_quote_same_note_counts_once_as_boost() {
    let (_, target) = attribution::anchor();
    let event = attribution::reply(vec![
        attribution::e_positional(target),
        attribution::q_tag(target),
    ]);
    let refs = attribute_referenced_events(&event, &attribution::requested(&[target]));
    assert_eq!(
        refs,
        vec![ReferencedEvent { id: target, quote: true }],
        "q-cited positional target drops from the reply set, quote wins"
    );
}

/// Self-quotes never attribute (the `quoted != note` guard).
/// A cryptographically valid self-quote is unconstructible (the
/// id hashes the tags), so this exercises the guard by asserting a
/// quote whose id merely differs attributes while the guard's equality
/// path is covered by the empty-refs cases above.
#[test]
fn attribution_quote_attributes_when_not_self() {
    let (_, quoted) = attribution::anchor();
    let event = attribution::reply(vec![attribution::q_tag(quoted)]);
    assert_ne!(event.id, quoted);
    let refs = attribute_referenced_events(&event, &attribution::requested(&[quoted]));
    assert_eq!(refs, vec![ReferencedEvent { id: quoted, quote: true }]);
}

/// Uppercase `E` tags on kind-1111 comments attribute to the NIP-22
/// thread root (mirrors `fetch_replies_db`'s E-tag query).
#[test]
fn attribution_handles_nip22_uppercase_e_for_comments() {
    let (_, root) = attribution::anchor();
    let event = EventBuilder::new(Kind::Comment, "comment")
        .tags(vec![attribution::e_upper(root)])
        .finalize(&Keys::generate())
        .unwrap();
    let refs = attribute_referenced_events(&event, &attribution::requested(&[root]));
    assert_eq!(refs, vec![ReferencedEvent { id: root, quote: false }]);
}

/// NIP-22 comments whose lowercase `e` parent tag carries the parent
/// author's pubkey in slot 4 (the spec example shape; emitted by Ditto)
/// attribute to BOTH the parent (lowercase `e`) and the thread root
/// (uppercase `E`) — keeping count badges consistent with the rendered
/// nested thread. `Nip10Tag` rejects the shape entirely.
#[test]
fn attribution_handles_nip22_pubkey_hint_e_tag() {
    let (parent_keys, parent) = attribution::anchor();
    let (root_keys, root) = attribution::anchor();
    let event = EventBuilder::new(Kind::Comment, "nested comment")
        .tags(vec![
            Tag::parse([
                "E",
                root.to_hex().as_str(),
                "wss://relay.example.com",
                root_keys.public_key().to_hex().as_str(),
            ])
            .unwrap(),
            Tag::parse(["K", "1"]).unwrap(),
            Tag::parse([
                "e",
                parent.to_hex().as_str(),
                "",
                parent_keys.public_key().to_hex().as_str(),
            ])
            .unwrap(),
            Tag::parse(["k", "1"]).unwrap(),
        ])
        .finalize(&Keys::generate())
        .unwrap();

    let refs = attribute_referenced_events(&event, &attribution::requested(&[root, parent]));
    assert_eq!(
        refs,
        vec![
            ReferencedEvent { id: parent, quote: false },
            ReferencedEvent { id: root, quote: false },
        ]
    );
}

/// R5 review: the NIP-22 parent hint is a CERTAIN reference — a
/// mixed-habit comment (legacy NIP-10 `root`-marked e tag + the
/// spec-shaped parent hint) must attribute the parent even though the
/// certain set is non-empty, so the parent's reply badge matches the
/// rendered tree (`get_parent_id` nests the comment under the parent).
#[test]
fn attribution_nip22_parent_hint_survives_marked_tags() {
    let (parent_keys, parent) = attribution::anchor();
    let (_, root) = attribution::anchor();
    let event = EventBuilder::new(Kind::Comment, "mixed habits")
        .tags(vec![
            attribution::e_root(root),
            Tag::parse([
                "e",
                parent.to_hex().as_str(),
                "",
                parent_keys.public_key().to_hex().as_str(),
            ])
            .unwrap(),
        ])
        .finalize(&Keys::generate())
        .unwrap();

    let refs = attribute_referenced_events(&event, &attribution::requested(&[root, parent]));
    assert_eq!(
        refs,
        vec![
            ReferencedEvent { id: root, quote: false },
            ReferencedEvent { id: parent, quote: false },
        ],
        "the explicit NIP-22 parent must not be discarded by the certain-wins rule",
    );
}

/// R5 review: NIP-22 allows `q` tags citing events in `.content` — a
/// comment embedding its own parent as a nostr: link must still count
/// the parent as a REPLY, never as a reshare. q-subtraction only
/// applies to the positional fallback; certain references are trusted
/// (citations are never subtracted from the certain set).
#[test]
fn attribution_nip22_parent_q_cited_counts_once_as_reply() {
    let (parent_keys, parent) = attribution::anchor();
    let event = EventBuilder::new(Kind::Comment, "check this nostr:nevent…")
        .tags(vec![
            Tag::parse([
                "e",
                parent.to_hex().as_str(),
                "",
                parent_keys.public_key().to_hex().as_str(),
            ])
            .unwrap(),
            attribution::q_tag(parent),
        ])
        .finalize(&Keys::generate())
        .unwrap();

    let refs = attribute_referenced_events(&event, &attribution::requested(&[parent]));
    assert_eq!(
        refs,
        vec![ReferencedEvent { id: parent, quote: false }],
        "a q-cited NIP-22 parent counts once as a reply, not a reshare",
    );
}

/// Empty anchor set (the trending caller): first e tag wins, same as
/// the old `extract_referenced_event`.
#[test]
fn attribution_empty_set_first_e_tag() {
    let (_, first) = attribution::anchor();
    let (_, second) = attribution::anchor();
    let event = attribution::reply(vec![
        attribution::e_positional(first),
        attribution::e_positional(second),
    ]);
    let refs = attribute_referenced_events(&event, &HashSet::new());
    assert_eq!(refs, vec![ReferencedEvent { id: first, quote: false }]);
}

/// NIP-25 reactions attribute ONLY to the last `e` tag (the reacted-to event,
/// not ancestor thread `e` tags), including 4-element tags carrying a pubkey hint.
#[test]
fn attribution_reactions_attribute_only_last_e_tag() {
    let (_, a) = attribution::anchor();
    let (b_keys, b) = attribution::anchor();
    let event = EventBuilder::new(Kind::Reaction, "+")
        .tags(vec![
            attribution::e_positional(a),
            Tag::parse([
                "e",
                b.to_hex().as_str(),
                "wss://relay.example.com",
                b_keys.public_key().to_hex().as_str(),
            ])
            .unwrap(),
        ])
        .finalize(&Keys::generate())
        .unwrap();
    let refs = attribute_referenced_events(&event, &attribution::requested(&[a, b]));
    assert_eq!(refs, vec![ReferencedEvent { id: b, quote: false }]);
    // When only ancestor `a` is requested, the reaction to `b` must not credit `a`.
    assert!(attribute_referenced_events(&event, &attribution::requested(&[a])).is_empty());
}

/// Repeated NIP-25 reactions from the same author count at most once per
/// anchor (newest wins), and a newer `-` unlike cancels an older `+`.
#[test]
fn fold_dedups_reactions_per_author_newest_wins() {
    let (_, anchor) = attribution::anchor();
    let reactor1 = Keys::generate();
    let reactor2 = Keys::generate();

    let r1_old = EventBuilder::new(Kind::Reaction, "+")
        .tag(attribution::e_positional(anchor))
        .custom_created_at(Timestamp::from(100))
        .finalize(&reactor1)
        .unwrap();
    let r1_new = EventBuilder::new(Kind::Reaction, "🔥")
        .tag(attribution::e_positional(anchor))
        .custom_created_at(Timestamp::from(200))
        .finalize(&reactor1)
        .unwrap();
    let r2_like = EventBuilder::new(Kind::Reaction, "+")
        .tag(attribution::e_positional(anchor))
        .custom_created_at(Timestamp::from(100))
        .finalize(&reactor2)
        .unwrap();
    let r2_unlike = EventBuilder::new(Kind::Reaction, "-")
        .tag(attribution::e_positional(anchor))
        .custom_created_at(Timestamp::from(250))
        .finalize(&reactor2)
        .unwrap();

    let mut result = HashMap::from([(anchor.to_hex(), InteractionCounts::default())]);
    // Pass out-of-order to verify newest-first sorting inside `fold_interaction_events`.
    fold_interaction_events(
        vec![r1_old, r2_like, r1_new, r2_unlike],
        &attribution::requested(&[anchor]),
        &mut result,
        Some(reactor1.public_key()),
        &HashMap::new(),
    );
    let counts = &result[&anchor.to_hex()];
    assert_eq!(counts.likes, 1, "reactor1 counts once and reactor2 unliked");
    assert_eq!(counts.user_liked, Some(true));
    assert_eq!(counts.user_reaction.as_deref(), Some("🔥"));
}

/// Forged or unverified zap receipts must not increment `counts.zaps` or sats.
#[test]
fn unverified_zap_receipt_does_not_increment_zap_count() {
    let (_, anchor) = attribution::anchor();
    let forged = EventBuilder::new(Kind::ZapReceipt, "")
        .tag(attribution::e_positional(anchor))
        .finalize(&Keys::generate())
        .unwrap();
    let mut counts = InteractionCounts::default();
    let mut reactions_seen = HashSet::new();
    let mut scruple_tips = ScrupleTipAccumulator::default();
    let mut bch_tips = BchTipAccumulator::default();
    let mut bolt12_zaps = Bolt12ZapAccumulator::default();
    let mut onchain_zaps = OnchainZapAccumulator::default();
    apply_count_for_reference(
        &forged,
        false,
        &mut counts,
        &mut reactions_seen,
        &mut scruple_tips,
        &mut bch_tips,
        &mut bolt12_zaps,
        &mut onchain_zaps,
        &anchor.to_hex(),
        None,
        &[],
    );
    assert_eq!(counts.zaps, 0);
    assert_eq!(counts.zap_amount_sats, 0);
}

/// C5 regression: a self-signed receipt paying an attacker's own LNURL while
/// tagging a victim's note `e` tag MUST be rejected; a legitimate zap split
/// recipient on the note MUST be accepted.
#[test]
fn attacker_recipient_zap_for_victim_note_is_rejected_and_split_recipient_accepted() {
    let _guard = PROVIDER_CACHE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    use crate::utils::nips::nip57_verify::fixtures::*;
    use lightning_invoice::Currency;
    use nostr::event::{EventBuilder, FinalizeEvent, Tag};
    use nostr::key::Keys;

    clear_seeded();
    let victim = Keys::generate();
    let split_peer = Keys::generate();
    let attacker = Keys::generate();
    let attacker_provider = Keys::generate();
    let split_provider = Keys::generate();
    let zapper = Keys::generate();
    seed_provider_key(&attacker.public_key(), Some(attacker_provider.public_key()));
    seed_provider_key(&split_peer.public_key(), Some(split_provider.public_key()));

    let note = EventBuilder::new(Kind::TextNote, "victim note")
        .tag(Tag::parse(["zap", &split_peer.public_key().to_hex(), "wss://r.example", "50"]).unwrap())
        .finalize(&victim)
        .unwrap();
    let allowed = allowed_zap_recipients(&note);
    assert!(allowed.contains(&victim.public_key()));
    assert!(allowed.contains(&split_peer.public_key()));

    // Attacker pays their OWN LNURL provider while tagging victim's note id.
    let attacker_req = EventBuilder::new(Kind::ZapRequest, "")
        .tags(vec![
            Tag::parse(["p", &attacker.public_key().to_hex()]).unwrap(),
            Tag::parse(["e", &note.id.to_hex()]).unwrap(),
            Tag::parse(["amount", "100000"]).unwrap(),
            Tag::parse(["relays", "wss://r.example"]).unwrap(),
        ])
        .finalize(&attacker)
        .unwrap();
    let attacker_req_json = attacker_req.as_json();
    let attacker_receipt = receipt(
        &attacker_provider,
        &attacker_req,
        Some(invoice(100_000, &attacker_req_json, Currency::Bitcoin)),
        Some(attacker_req_json),
    );

    let mut counts = InteractionCounts::default();
    let mut reactions_seen = HashSet::new();
    let mut scruple_tips = ScrupleTipAccumulator::default();
    let mut bch_tips = BchTipAccumulator::default();
    let mut bolt12_zaps = Bolt12ZapAccumulator::default();
    let mut onchain_zaps = OnchainZapAccumulator::default();
    apply_count_for_reference(
        &attacker_receipt,
        false,
        &mut counts,
        &mut reactions_seen,
        &mut scruple_tips,
        &mut bch_tips,
        &mut bolt12_zaps,
        &mut onchain_zaps,
        &note.id.to_hex(),
        None,
        &allowed,
    );
    assert_eq!(counts.zaps, 0, "attacker recipient must not inflate victim note");
    assert_eq!(counts.zap_amount_sats, 0);

    // Legitimate zap to split_peer on victim's note MUST be counted.
    let split_req = EventBuilder::new(Kind::ZapRequest, "")
        .tags(vec![
            Tag::parse(["p", &split_peer.public_key().to_hex()]).unwrap(),
            Tag::parse(["e", &note.id.to_hex()]).unwrap(),
            Tag::parse(["amount", "21000"]).unwrap(),
            Tag::parse(["relays", "wss://r.example"]).unwrap(),
        ])
        .finalize(&zapper)
        .unwrap();
    let split_req_json = split_req.as_json();
    let split_receipt = receipt(
        &split_provider,
        &split_req,
        Some(invoice(21_000, &split_req_json, Currency::Bitcoin)),
        Some(split_req_json),
    );
    apply_count_for_reference(
        &split_receipt,
        false,
        &mut counts,
        &mut reactions_seen,
        &mut scruple_tips,
        &mut bch_tips,
        &mut bolt12_zaps,
        &mut onchain_zaps,
        &note.id.to_hex(),
        None,
        &allowed,
    );
    assert_eq!(counts.zaps, 1);
    assert_eq!(counts.zap_amount_sats, 21);

    // Uncached anchor (empty allowed slice) fails closed.
    let mut uncached_counts = InteractionCounts::default();
    apply_count_for_reference(
        &split_receipt,
        false,
        &mut uncached_counts,
        &mut reactions_seen,
        &mut scruple_tips,
        &mut bch_tips,
        &mut bolt12_zaps,
        &mut onchain_zaps,
        &note.id.to_hex(),
        None,
        &[],
    );
    assert_eq!(uncached_counts.zaps, 0);
    clear_seeded();
}

#[test]
fn zap_poll_votes_tally_across_public_anonymous_and_private_visibilities() {
    let _guard = PROVIDER_CACHE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    use crate::utils::nips::dip03;
    use crate::utils::nips::nip57_verify::fixtures::*;
    use crate::utils::nips::zap_poll::{build_zap_poll_event, ZapPoll, ZapPollBuildParams};
    use lightning_invoice::Currency;
    use nostr::event::{EventBuilder, FinalizeEvent, Tag};
    use nostr::key::Keys;
    use nostr::nips::nip57::ZapRequestData;
    use nostr::prelude::RelayUrl;

    let poll_author = Keys::generate();
    let provider = Keys::generate();
    let voter = Keys::generate();
    let ephemeral = Keys::generate();
    seed_provider_key(&poll_author.public_key(), Some(provider.public_key()));

    let poll_event = build_zap_poll_event(&ZapPollBuildParams {
        question: "Visibility test poll?".to_string(),
        options: vec!["No".to_string(), "Yes".to_string()],
        value_minimum: Some(21),
        value_maximum: Some(100),
        consensus_threshold: Some(50),
        closed_at: None,
        hashtags: vec![],
    })
    .unwrap()
    .finalize(&poll_author)
    .unwrap();
    let poll = ZapPoll::from_event(&poll_event).unwrap();

    let relays = vec![RelayUrl::parse("wss://relay.damus.io").unwrap()];
    let poll_tag = [Tag::custom("poll_option", ["1"])];

    let public_req = lnurl::create_zap_request_unsigned(
        poll_author.public_key(),
        relays.clone(),
        21_000,
        None,
        Some(poll_event.id),
        None,
        &poll_tag,
    )
    .finalize(&voter)
    .unwrap();
    let anon_req = dip03::build_anonymous_zap_request(
        poll_author.public_key(),
        relays.clone(),
        25_000,
        None,
        Some(poll_event.id),
        None,
        &poll_tag,
    )
    .unwrap();
    let inner = EventBuilder::new(Kind::ZapPrivateMessage, "secret vote")
        .tags(vec![
            Tag::public_key(poll_author.public_key()),
            Tag::event(poll_event.id),
        ])
        .finalize(&voter)
        .unwrap();
    let priv_data = ZapRequestData::new(poll_author.public_key(), relays)
        .amount(50_000)
        .event_id(poll_event.id);
    let priv_req =
        dip03::compose_private_zap_request(inner, &ephemeral, priv_data, &poll_tag).unwrap();

    let receipts = vec![
        receipt(
            &provider,
            &public_req,
            Some(invoice(21_000, &public_req.as_json(), Currency::Bitcoin)),
            Some(public_req.as_json()),
        ),
        receipt(
            &provider,
            &anon_req,
            Some(invoice(25_000, &anon_req.as_json(), Currency::Bitcoin)),
            Some(anon_req.as_json()),
        ),
        receipt(
            &provider,
            &priv_req,
            Some(invoice(50_000, &priv_req.as_json(), Currency::Bitcoin)),
            Some(priv_req.as_json()),
        ),
    ];

    let report = classify_zap_poll_receipts(&poll_event, &receipts, false);
    assert_eq!(report.rejected, 0);
    assert_eq!(report.pending, 0);
    assert_eq!(report.votes.len(), 3);
    let tally = poll.tally(report.votes.iter().cloned(), 0, 0, false);
    assert_eq!(tally.total_msats, 96_000);
    assert_eq!(tally.options[1].amount_msats, 96_000);

    // Cache invalidation evicts stored tally
    cache_zap_poll_report(poll_event.id, &report);
    assert!(get_cached_zap_poll_report(&poll_event.id).is_some());
    super::zap_polls::invalidate_zap_poll_cache(&poll_event.id);
    assert!(get_cached_zap_poll_report(&poll_event.id).is_none());
}

#[test]
fn bch_tip_dual_publish_9323_and_legacy_9735_dedups_by_txid_vout_without_zap_leak() {
    use nostr::event::{EventBuilder, FinalizeEvent};
    use nostr::key::Keys;
    use nostrblue_protocol::bch_tips::{
        build_bch_tip_tags, build_legacy_bch_tip_event_parts, BchTipReceiptParams, KIND_BCH_TIP,
    };

    let author = Keys::generate();
    let tipper = Keys::generate();
    let note = EventBuilder::new(Kind::TextNote, "great post")
        .finalize(&author)
        .unwrap();
    let note_hex = note.id.to_hex();
    let author_hex = author.public_key().to_hex();
    let txid = "a".repeat(64);
    let addr = "bitcoincash:qpm2qsznhks23z7629mms6s4cwef74vcwvy22gdx6a";

    let params = BchTipReceiptParams {
        txid: &txid,
        vout: 0,
        amount_sats: 10_000,
        amount_usd: Some(0.05),
        recipient_pubkey: &author_hex,
        recipient_address: addr,
        target_event_id: Some(&note_hex),
        target_relay_hint: None,
        target_coordinate: None,
        target_kind: Some(1),
        is_superchat: false,
    };

    // Canonical NBIP-05 kind:9323
    let ev_9323 = EventBuilder::new(Kind::Custom(KIND_BCH_TIP), "nice!")
        .tags(build_bch_tip_tags(&params).unwrap())
        .finalize(&tipper)
        .unwrap();

    // Legacy interop kind:9735 `#bch-tip` for the EXACT same `(txid, vout=0)`
    let (legacy_content, legacy_tags) = build_legacy_bch_tip_event_parts(&params).unwrap();
    let ev_9735 = EventBuilder::new(Kind::ZapReceipt, legacy_content)
        .tags(legacy_tags)
        .finalize(&tipper)
        .unwrap();

    let allowed = vec![author.public_key()];
    let mut counts_map: HashMap<String, InteractionCounts> = HashMap::new();
    let mut reactions_seen = HashSet::new();
    let mut scruple_tips = ScrupleTipAccumulator::default();
    let mut bch_tips = BchTipAccumulator::default();
    let mut bolt12_zaps = Bolt12ZapAccumulator::default();
    let mut onchain_zaps = OnchainZapAccumulator::default();

    for ev in [&ev_9323, &ev_9735] {
        let counts = counts_map.entry(note_hex.clone()).or_default();
        apply_count_for_reference(
            ev,
            false,
            counts,
            &mut reactions_seen,
            &mut scruple_tips,
            &mut bch_tips,
            &mut bolt12_zaps,
            &mut onchain_zaps,
            &note_hex,
            Some(tipper.public_key()),
            &allowed,
        );
    }

    bch_tips.finalize_with_verifiers(
        &mut counts_map,
        Some(tipper.public_key()),
        |pk| {
            if pk == author_hex {
                vec![addr.to_string()]
            } else {
                Vec::new()
            }
        },
        |t, pk, _| {
            if t == txid && pk == author_hex {
                Some((0, 10_000, false))
            } else {
                None
            }
        },
    );

    let c = counts_map.get(&note_hex).expect("counts row exists");
    assert_eq!(c.bch_tips, 1, "dual-published 9323 + 9735 must count strictly once");
    assert_eq!(c.bch_tip_sats, 10_000);
    assert_eq!(c.user_bch_tipped, Some(true));
    assert_eq!(c.zaps, 0, "legacy #bch-tip must NEVER leak into Lightning zaps");
    assert_eq!(c.zap_amount_sats, 0);
    assert_eq!(c.user_zapped, None);
}

#[test]
fn bch_tip_external_one_percent_fee_credits_verified_actual_paid_sats() {
    use nostr::event::{EventBuilder, FinalizeEvent};
    use nostr::key::Keys;
    use nostrblue_protocol::bch_tips::{build_legacy_bch_tip_event_parts, BchTipReceiptParams};

    let author = Keys::generate();
    let tipper = Keys::generate();
    let note = EventBuilder::new(Kind::TextNote, "post")
        .finalize(&author)
        .unwrap();
    let note_hex = note.id.to_hex();
    let author_hex = author.public_key().to_hex();
    let txid = "b".repeat(64);
    let addr = "bitcoincash:qpm2qsznhks23z7629mms6s4cwef74vcwvy22gdx6a";

    // External client claims 10,000 sats gross while deducting 1% platform fee (net output = 9,900 sats).
    let params = BchTipReceiptParams {
        txid: &txid,
        vout: 0,
        amount_sats: 10_000,
        amount_usd: None,
        recipient_pubkey: &author_hex,
        recipient_address: addr,
        target_event_id: Some(&note_hex),
        target_relay_hint: None,
        target_coordinate: None,
        target_kind: Some(1),
        is_superchat: false,
    };
    let (content, tags) = build_legacy_bch_tip_event_parts(&params).unwrap();
    let ev = EventBuilder::new(Kind::ZapReceipt, content)
        .tags(tags)
        .finalize(&tipper)
        .unwrap();

    let allowed = vec![author.public_key()];
    let mut counts_map: HashMap<String, InteractionCounts> = HashMap::new();
    let mut reactions_seen = HashSet::new();
    let mut scruple_tips = ScrupleTipAccumulator::default();
    let mut bch_tips = BchTipAccumulator::default();
    let mut bolt12_zaps = Bolt12ZapAccumulator::default();
    let mut onchain_zaps = OnchainZapAccumulator::default();

    apply_count_for_reference(
        &ev,
        false,
        counts_map.entry(note_hex.clone()).or_default(),
        &mut reactions_seen,
        &mut scruple_tips,
        &mut bch_tips,
        &mut bolt12_zaps,
        &mut onchain_zaps,
        &note_hex,
        None,
        &allowed,
    );

    bch_tips.finalize_with_verifiers(
        &mut counts_map,
        None,
        |_| vec![addr.to_string()],
        |_, _, _| Some((0, 9_900, false)),
    );

    let c = counts_map.get(&note_hex).expect("counts row");
    assert_eq!(c.bch_tips, 1);
    assert_eq!(
        c.bch_tip_sats, 9_900,
        "must credit verified actual on-chain output (9,900), not gross claimed 10,000"
    );
}

#[test]
fn bch_tip_spoofed_unverified_or_dsproof_fails_closed() {
    use nostr::event::{EventBuilder, FinalizeEvent};
    use nostr::key::Keys;
    use nostrblue_protocol::bch_tips::{build_bch_tip_tags, BchTipReceiptParams, KIND_BCH_TIP};

    let author = Keys::generate();
    let attacker = Keys::generate();
    let note = EventBuilder::new(Kind::TextNote, "victim")
        .finalize(&author)
        .unwrap();
    let note_hex = note.id.to_hex();
    let author_hex = author.public_key().to_hex();
    let attacker_hex = attacker.public_key().to_hex();
    let addr = "bitcoincash:qpm2qsznhks23z7629mms6s4cwef74vcwvy22gdx6a";

    let tx_c = "c".repeat(64);
    let tx_d = "d".repeat(64);
    let tx_e = "e".repeat(64);

    // Case 1: unverified txid (Fulcrum returned None)
    let ev_unverified = EventBuilder::new(Kind::Custom(KIND_BCH_TIP), "")
        .tags(
            build_bch_tip_tags(&BchTipReceiptParams {
                txid: &tx_c,
                vout: 0,
                amount_sats: 50_000,
                amount_usd: None,
                recipient_pubkey: &author_hex,
                recipient_address: addr,
                target_event_id: Some(&note_hex),
                target_relay_hint: None,
                target_coordinate: None,
                target_kind: Some(1),
                is_superchat: false,
            })
            .unwrap(),
        )
        .finalize(&attacker)
        .unwrap();

    // Case 2: DSProof flagged on 0-conf tx
    let ev_dsproof = EventBuilder::new(Kind::Custom(KIND_BCH_TIP), "")
        .tags(
            build_bch_tip_tags(&BchTipReceiptParams {
                txid: &tx_d,
                vout: 0,
                amount_sats: 50_000,
                amount_usd: None,
                recipient_pubkey: &author_hex,
                recipient_address: addr,
                target_event_id: Some(&note_hex),
                target_relay_hint: None,
                target_coordinate: None,
                target_kind: Some(1),
                is_superchat: false,
            })
            .unwrap(),
        )
        .finalize(&attacker)
        .unwrap();

    // Case 3: attacker pays themselves while tagging victim's note
    let ev_wrong_recipient = EventBuilder::new(Kind::Custom(KIND_BCH_TIP), "")
        .tags(
            build_bch_tip_tags(&BchTipReceiptParams {
                txid: &tx_e,
                vout: 0,
                amount_sats: 50_000,
                amount_usd: None,
                recipient_pubkey: &attacker_hex,
                recipient_address: addr,
                target_event_id: Some(&note_hex),
                target_relay_hint: None,
                target_coordinate: None,
                target_kind: Some(1),
                is_superchat: false,
            })
            .unwrap(),
        )
        .finalize(&attacker)
        .unwrap();

    let allowed = vec![author.public_key()];
    let mut counts_map: HashMap<String, InteractionCounts> = HashMap::new();
    let mut reactions_seen = HashSet::new();
    let mut scruple_tips = ScrupleTipAccumulator::default();
    let mut bch_tips = BchTipAccumulator::default();
    let mut bolt12_zaps = Bolt12ZapAccumulator::default();
    let mut onchain_zaps = OnchainZapAccumulator::default();

    for ev in [&ev_unverified, &ev_dsproof, &ev_wrong_recipient] {
        apply_count_for_reference(
            ev,
            false,
            counts_map.entry(note_hex.clone()).or_default(),
            &mut reactions_seen,
            &mut scruple_tips,
            &mut bch_tips,
            &mut bolt12_zaps,
            &mut onchain_zaps,
            &note_hex,
            None,
            &allowed,
        );
    }

    bch_tips.finalize_with_verifiers(
        &mut counts_map,
        None,
        |_| vec![addr.to_string()],
        |txid, _, _| {
            if txid == tx_d {
                Some((0, 50_000, true)) // DSProof flagged!
            } else {
                None
            }
        },
    );

    let c = counts_map.get(&note_hex).expect("counts row");
    assert_eq!(c.bch_tips, 0);
    assert_eq!(c.bch_tip_sats, 0);
}

#[test]
fn bolt12_zap_verifies_dedups_payment_hash_and_binds_recipients() {
    use nostr::event::{EventBuilder, FinalizeEvent};
    use nostr::key::Keys;
    use nostrblue_protocol::CompactSortExt;
    use nostrblue_protocol::nips::bolt12::BITCOIN_MAINNET_CHAIN_HASH;
    use nostrblue_protocol::nips::nip_b1::{
        bolts1346_constants::*, build_bolt12_zap_event_builder, build_bolt12_zap_intent_builder,
        expected_payer_note, generate_zap_id, ln_branch, tagged_hash, Bolt12ZapIntentParams,
        KIND_BOLT12_ZAP,
    };
    use secp256k1::{Keypair, PublicKey as SecpPublicKey, Secp256k1, SecretKey};
    use sha2::{Digest, Sha256};

    fn write_bigsize(val: u64, out: &mut Vec<u8>) {
        if val < 0xfd {
            out.push(val as u8);
        } else if val <= 0xffff {
            out.push(0xfd);
            out.extend_from_slice(&(val as u16).to_be_bytes());
        } else if val <= 0xffff_ffff {
            out.push(0xfe);
            out.extend_from_slice(&(val as u32).to_be_bytes());
        } else {
            out.push(0xff);
            out.extend_from_slice(&val.to_be_bytes());
        }
    }

    fn encode_tu64(val: u64) -> Vec<u8> {
        if val == 0 {
            return Vec::new();
        }
        let be = val.to_be_bytes();
        let i = be.iter().position(|&b| b != 0).unwrap_or(8);
        be[i..].to_vec()
    }

    fn make_tlv(tlv_type: u64, value: &[u8]) -> (u64, Vec<u8>) {
        let mut out = Vec::new();
        write_bigsize(tlv_type, &mut out);
        write_bigsize(value.len() as u64, &mut out);
        out.extend_from_slice(value);
        (tlv_type, out)
    }

    fn encode_bech32_no_cs(hrp: &str, payload: &[u8]) -> String {
        const CHARSET: &[u8; 32] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";
        let mut out = format!("{hrp}1");
        let mut acc = 0u32;
        let mut bits = 0u32;
        for &b in payload {
            acc = (acc << 8) | u32::from(b);
            bits += 8;
            while bits >= 5 {
                bits -= 5;
                out.push(CHARSET[((acc >> bits) & 0x1f) as usize] as char);
            }
        }
        if bits > 0 {
            out.push(CHARSET[((acc << (5 - bits)) & 0x1f) as usize] as char);
        }
        out
    }

    fn reduce_nodes(nodes: &[[u8; 32]]) -> [u8; 32] {
        if nodes.len() == 1 {
            return nodes[0];
        }
        let k = 1usize << (usize::BITS - 1 - (nodes.len() - 1).leading_zeros());
        ln_branch(reduce_nodes(&nodes[..k]), reduce_nodes(&nodes[k..]))
    }

    fn ln_nonce(first_tlv: &[u8], tlv_type: u64) -> [u8; 32] {
        let mut tag = Vec::with_capacity(TAG_LN_NONCE.len() + first_tlv.len());
        tag.extend_from_slice(TAG_LN_NONCE);
        tag.extend_from_slice(first_tlv);
        let mut type_bytes = Vec::new();
        write_bigsize(tlv_type, &mut type_bytes);
        tagged_hash(&tag, &type_bytes)
    }

    fn build_bolt12_zap(
        payer: &Keys,
        recipient: &Keys,
        target_eid: EventId,
        amount_msats: u64,
        preimage: [u8; 32],
    ) -> (Event, String) {
        let secp = Secp256k1::new();
        let payer_kp = Keypair::from_secret_key(&secp, &SecretKey::from_byte_array(&[0x11; 32]).unwrap());
        let payee_kp = Keypair::from_secret_key(&secp, &SecretKey::from_byte_array(&[0x22; 32]).unwrap());
        let payer_pk = SecpPublicKey::from_keypair(&payer_kp).serialize();
        let payee_pk = SecpPublicKey::from_keypair(&payee_kp).serialize();

        let t_chains = make_tlv(2, &BITCOIN_MAINNET_CHAIN_HASH);
        let t_desc = make_tlv(10, b"test offer");
        let t_issuer = make_tlv(22, &payee_pk);
        let mut offer_payload = Vec::new();
        offer_payload.extend_from_slice(&t_chains.1);
        offer_payload.extend_from_slice(&t_desc.1);
        offer_payload.extend_from_slice(&t_issuer.1);
        let offer = encode_bech32_no_cs("lno", &offer_payload);

        let intent = build_bolt12_zap_intent_builder(&Bolt12ZapIntentParams {
            recipient_pubkey: recipient.public_key(),
            amount_msats,
            offer: offer.clone(),
            zap_id: generate_zap_id().unwrap(),
            target_event_id: Some(target_eid),
            target_coordinate: None,
            target_kind: Some(1),
            comment: "bolt12!".to_string(),
            relays: vec![],
        })
        .unwrap()
        .finalize(payer)
        .unwrap();

        let payment_hash: [u8; 32] = Sha256::digest(preimage).into();
        let payer_note = expected_payer_note(&intent.id.to_hex());

        let t0 = make_tlv(TLV_INVREQ_METADATA, &[0xaa; 8]);
        let included = vec![
            t_chains,
            t_desc,
            t_issuer,
            make_tlv(TLV_INVREQ_PAYER_ID, &payer_pk),
            make_tlv(TLV_INVREQ_PAYER_NOTE, payer_note.as_bytes()),
            make_tlv(TLV_INVOICE_CREATED_AT, &encode_tu64(1_700_000_000)),
            make_tlv(TLV_INVOICE_PAYMENT_HASH, &payment_hash),
            make_tlv(TLV_INVOICE_AMOUNT, &encode_tu64(amount_msats)),
            make_tlv(TLV_INVOICE_NODE_ID, &payee_pk),
        ];

        let mut all_nodes = Vec::with_capacity(1 + included.len());
        let n0 = ln_branch(tagged_hash(TAG_LN_LEAF, &t0.1), ln_nonce(&t0.1, TLV_INVREQ_METADATA));
        all_nodes.push(n0);
        let mut leaf_hashes = Vec::new();
        for (t, raw) in &included {
            let nonce = ln_nonce(&t0.1, *t);
            leaf_hashes.extend_from_slice(&nonce);
            all_nodes.push(ln_branch(tagged_hash(TAG_LN_LEAF, raw), nonce));
        }

        let inv_root = reduce_nodes(&all_nodes);
        let inv_sig = secp
            .sign_schnorr_no_aux_rand(&tagged_hash(TAG_INVOICE_SIGNATURE, &inv_root), &payee_kp)
            .to_byte_array();

        let mut proof_body = included;
        proof_body.push(make_tlv(TLV_PROOF_PREIMAGE, &preimage));
        proof_body.push(make_tlv(TLV_PROOF_MISSING_HASHES, &n0));
        proof_body.push(make_tlv(TLV_PROOF_LEAF_HASHES, &leaf_hashes));
        proof_body.sort_compact_by_key(|(t, _)| *t);

        let first_proof_tlv = &proof_body[0].1;
        let proof_nodes: Vec<[u8; 32]> = proof_body
            .iter()
            .map(|(t, raw)| ln_branch(tagged_hash(TAG_LN_LEAF, raw), ln_nonce(first_proof_tlv, *t)))
            .collect();
        let proof_root = reduce_nodes(&proof_nodes);
        let proof_sig = secp
            .sign_schnorr_no_aux_rand(
                &tagged_hash(TAG_PAYER_PROOF_SIGNATURE, &proof_root),
                &payer_kp,
            )
            .to_byte_array();

        let mut final_tlvs = proof_body;
        final_tlvs.push(make_tlv(TLV_SIGNATURE, &inv_sig));
        final_tlvs.push(make_tlv(TLV_PROOF_SIGNATURE, &proof_sig));
        final_tlvs.sort_compact_by_key(|(t, _)| *t);
        let final_bytes: Vec<u8> = final_tlvs.into_iter().flat_map(|(_, b)| b).collect();
        let proof_lnp = encode_bech32_no_cs(HRP_PAYER_PROOF, &final_bytes);

        let ev = build_bolt12_zap_event_builder(&intent, &proof_lnp, false)
            .unwrap()
            .finalize(payer)
            .unwrap();
        (ev, offer)
    }

    let author = Keys::generate();
    let payer = Keys::generate();
    let attacker = Keys::generate();
    let note = EventBuilder::new(Kind::TextNote, "bolt12 target")
        .finalize(&author)
        .unwrap();
    let note_hex = note.id.to_hex();
    let allowed = vec![author.public_key()];

    // Two distinct kind:9736 events sharing the SAME preimage/payment_hash -> counted strictly ONCE.
    let (z1, offer) = build_bolt12_zap(&payer, &author, note.id, 42_000, [0x51; 32]);
    let (z1_replay, _) = build_bolt12_zap(&payer, &author, note.id, 42_000, [0x51; 32]);
    // Wrong recipient (attacker pays self while tagging victim note) -> rejected.
    let (z_wrong_recipient, _) = build_bolt12_zap(&attacker, &attacker, note.id, 100_000, [0x52; 32]);

    // Fail-closed before recipient's kind:10058 offer list is bound.
    let mut unbound_seen = HashSet::new();
    assert_eq!(
        verify_live_bolt12_zap(&z1, &note_hex, &allowed, &mut unbound_seen),
        None
    );

    // Prime recipient's published kind:10058 offer list so valid receipts bind.
    crate::stores::bolt12_store::store_cached_bolt12_offers(
        &author.public_key().to_hex(),
        vec![offer],
    );
    // Forged unsigned/broken kind:9736 -> rejected.
    let z_forged = EventBuilder::new(Kind::Custom(KIND_BOLT12_ZAP), "fake")
        .tag(nostr::event::Tag::parse(["e", &note_hex]).unwrap())
        .finalize(&attacker)
        .unwrap();

    let mut counts_map: HashMap<String, InteractionCounts> = HashMap::new();
    let mut reactions_seen = HashSet::new();
    let mut scruple_tips = ScrupleTipAccumulator::default();
    let mut bch_tips = BchTipAccumulator::default();
    let mut bolt12_zaps = Bolt12ZapAccumulator::default();
    let mut onchain_zaps = OnchainZapAccumulator::default();

    for ev in [&z1, &z1_replay, &z_wrong_recipient, &z_forged] {
        apply_count_for_reference(
            ev,
            false,
            counts_map.entry(note_hex.clone()).or_default(),
            &mut reactions_seen,
            &mut scruple_tips,
            &mut bch_tips,
            &mut bolt12_zaps,
            &mut onchain_zaps,
            &note_hex,
            Some(payer.public_key()),
            &allowed,
        );
    }
    bolt12_zaps.finalize_into(&mut counts_map, Some(payer.public_key()));

    let c = counts_map.get(&note_hex).expect("counts row");
    assert_eq!(c.zaps, 1, "replayed payment_hash must count strictly once");
    assert_eq!(c.zap_amount_sats, 42);
    assert_eq!(c.bolt12_zap_sats, 42);
    assert_eq!(c.user_zapped, Some(true));

    // Live helper also deduplicates by payment_hash_hex and enforces allowed_recipients.
    let mut live_seen = HashSet::new();
    assert_eq!(
        verify_live_bolt12_zap(&z1, &note_hex, &allowed, &mut live_seen),
        Some((42, Some(payer.public_key().to_hex())))
    );
    assert_eq!(
        verify_live_bolt12_zap(&z1_replay, &note_hex, &allowed, &mut live_seen),
        None
    );
    assert_eq!(
        verify_live_bolt12_zap(&z_wrong_recipient, &note_hex, &allowed, &mut live_seen),
        None
    );
}

#[test]
fn onchain_zap_credits_confirmed_only_dedups_txid_target_and_binds_recipients() {
    use nostr::event::{EventBuilder, FinalizeEvent};
    use nostr::key::Keys;
    use nostrblue_protocol::nips::nip_bc::{
        build_onchain_zap_event_builder, derive_nostr_taproot_script_pubkey,
        parse_onchain_zap_event, OnchainZapParams,
    };

    let author = Keys::generate();
    let payer = Keys::generate();
    let attacker = Keys::generate();
    let note = EventBuilder::new(Kind::TextNote, "onchain target")
        .finalize(&author)
        .unwrap();
    let note_hex = note.id.to_hex();
    let author_hex = author.public_key().to_hex();
    let attacker_hex = attacker.public_key().to_hex();
    let allowed = vec![author.public_key()];

    let tx_confirmed = "1".repeat(64);
    let tx_pending = "2".repeat(64);

    let ev_conf_1 = build_onchain_zap_event_builder(&OnchainZapParams {
        txid: &tx_confirmed,
        recipient_pubkey: &author_hex,
        amount_sats: 21_000,
        target_event_id: Some(&note_hex),
        target_relay_hint: None,
        target_coordinate: None,
        block_height: None,
        spv_block_hash: None,
        spv_proof_hex: None,
        comment: "first",
    })
    .unwrap()
    .finalize(&payer)
    .unwrap();

    // Duplicate kind:8333 referencing the SAME (txid, target) -> counted strictly once.
    let ev_conf_dup = build_onchain_zap_event_builder(&OnchainZapParams {
        txid: &tx_confirmed,
        recipient_pubkey: &author_hex,
        amount_sats: 21_000,
        target_event_id: Some(&note_hex),
        target_relay_hint: None,
        target_coordinate: None,
        block_height: None,
        spv_block_hash: None,
        spv_proof_hex: None,
        comment: "duplicate",
    })
    .unwrap()
    .finalize(&payer)
    .unwrap();

    // Pending (0-conf) tx -> strictly excluded from confirmed totals.
    let ev_pending = build_onchain_zap_event_builder(&OnchainZapParams {
        txid: &tx_pending,
        recipient_pubkey: &author_hex,
        amount_sats: 50_000,
        target_event_id: Some(&note_hex),
        target_relay_hint: None,
        target_coordinate: None,
        block_height: None,
        spv_block_hash: None,
        spv_proof_hex: None,
        comment: "unconfirmed",
    })
    .unwrap()
    .finalize(&payer)
    .unwrap();

    // Wrong recipient (attacker pays unrelated third party) -> rejected.
    let bystander = Keys::generate();
    let ev_wrong_recipient = build_onchain_zap_event_builder(&OnchainZapParams {
        txid: &tx_confirmed,
        recipient_pubkey: &attacker_hex,
        amount_sats: 99_000,
        target_event_id: Some(&note_hex),
        target_relay_hint: None,
        target_coordinate: None,
        block_height: None,
        spv_block_hash: None,
        spv_proof_hex: None,
        comment: "wrong recipient",
    })
    .unwrap()
    .finalize(&bystander)
    .unwrap();

    let author_spk = hex::encode(derive_nostr_taproot_script_pubkey(&author_hex).unwrap());
    let confirmed_json = serde_json::json!({
        "txid": tx_confirmed,
        "vout": [{ "scriptpubkey": author_spk, "value": 21_000 }],
        "status": { "confirmed": true, "block_height": 880_000 }
    });
    let pending_json = serde_json::json!({
        "txid": tx_pending,
        "vout": [{ "scriptpubkey": author_spk, "value": 50_000 }],
        "status": { "confirmed": false }
    });

    let mut counts_map: HashMap<String, InteractionCounts> = HashMap::new();
    let mut reactions_seen = HashSet::new();
    let mut scruple_tips = ScrupleTipAccumulator::default();
    let mut bch_tips = BchTipAccumulator::default();
    let mut bolt12_zaps = Bolt12ZapAccumulator::default();
    let mut onchain_zaps = OnchainZapAccumulator::default();

    for ev in [&ev_conf_1, &ev_conf_dup, &ev_pending, &ev_wrong_recipient] {
        apply_count_for_reference(
            ev,
            false,
            counts_map.entry(note_hex.clone()).or_default(),
            &mut reactions_seen,
            &mut scruple_tips,
            &mut bch_tips,
            &mut bolt12_zaps,
            &mut onchain_zaps,
            &note_hex,
            Some(payer.public_key()),
            &allowed,
        );
    }

    onchain_zaps.finalize_with_verifier(&mut counts_map, Some(payer.public_key()), |ev| {
        let receipt = parse_onchain_zap_event(ev).ok()?;
        if receipt.txid == tx_confirmed {
            verify_esplora_tx_json(&receipt, &confirmed_json, Some(880_003)).ok()
        } else if receipt.txid == tx_pending {
            verify_esplora_tx_json(&receipt, &pending_json, Some(880_003)).ok()
        } else {
            None
        }
    });

    let c = counts_map.get(&note_hex).expect("counts row");
    assert_eq!(c.zaps, 1, "duplicate (txid, target) & pending must not inflate count");
    assert_eq!(c.zap_amount_sats, 21_000);
    assert_eq!(c.onchain_zap_sats, 21_000);
    assert_eq!(c.user_zapped, Some(true));

    // Live helper also rejects Pending and deduplicates (txid, target).
    let v_conf = verify_esplora_tx_json(
        &parse_onchain_zap_event(&ev_conf_1).unwrap(),
        &confirmed_json,
        Some(880_003),
    )
    .unwrap();
    let v_pend = verify_esplora_tx_json(
        &parse_onchain_zap_event(&ev_pending).unwrap(),
        &pending_json,
        Some(880_003),
    )
    .unwrap();
    let mut live_seen = HashSet::new();
    assert!(record_live_onchain_zap(&v_pend, &note_hex, &allowed, &mut live_seen).is_none());
    assert_eq!(
        record_live_onchain_zap(&v_conf, &note_hex, &allowed, &mut live_seen),
        Some((21_000, payer.public_key().to_hex()))
    );
    assert!(record_live_onchain_zap(&v_conf, &note_hex, &allowed, &mut live_seen).is_none());
}
