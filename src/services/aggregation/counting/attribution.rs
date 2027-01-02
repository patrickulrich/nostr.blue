use super::super::*;
use super::onchain_zap_verify::{onchain_zap_outpoint_key, OnchainZapVerifier, VerifiedOnchainZap};
use super::zap_verify::verified_zap_for_recipients;
use crate::stores::bolt12_store::{
    self, Bolt12OfferBinding,
};
use nostr::nips::nip10::Nip10Tag;
use nostr::prelude::{Event, EventId, Kind};
use nostrblue_protocol::CompactSortExt;
use nostrblue_protocol::nips::nip_b1::{
    verify_bolt12_zap_event, VerifiedBolt12Zap, KIND_BOLT12_ZAP,
};
use nostrblue_protocol::nips::nip_bc::{parse_onchain_zap_event, KIND_ONCHAIN_ZAP};
use std::collections::{HashMap, HashSet};


/// A requested anchor event referenced by an interaction event, and how it
/// was referenced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ReferencedEvent {
    pub id: EventId,
    /// The reference came from a NIP-18 `q` tag (a quote) — it counts as a
    /// reshare, never a reply (the NIP-18 quote rule).
    pub quote: bool,
}

/// Marker-aware, multi-id attribution of an interaction event to a set of
/// requested anchor ids — the counting twin of the thread-tree builder
/// (`get_parent_id`), so count badges and rendered comments finally agree.
/// The rule set (reply attribution, citation exclusion, quote-as-boost):
///
/// * Reply attribution: every marked `root`/`reply` e tag (the "certain"
///   set) — or, when none are marked, the positional (unmarked) e tags
///   (the legacy fallback). When the certain set is non-empty, positional
///   tags are discarded entirely.
/// * Mention-marked e tags never attribute (quotes-by-e-tag are not
///   replies). Detected via the raw tag slice because nostr 0.45's
///   `Nip10Tag` parses `"mention"` markers as `None`.
/// * Ids also cited via `q` tags are subtracted from the positional
///   fallback (a note that replies to AND quotes the same note counts
///   once — as a boost). Marked tags are trusted and not subtracted.
/// * Uppercase `E` tags on kind-1111 comments attribute to the NIP-22
///   thread root (mirrors `fetch_replies_db`'s E-tag query).
/// * Lowercase `e` tags on kind-1111 comments that carry the NIP-22 parent
///   pubkey hint in slot 4 (`["e", <id>, <relay>, <pubkey>]`) attribute to
///   that parent as a CERTAIN reference (R5 review) — per the spec the
///   parent `e` MUST point at the parent, an explicit reference rather
///   than a positional guess, so it survives the certain-wins discard and
///   is exempt from q-subtraction (marked reply-tos are the root +
///   parent ids, and there are no unmarked ones). `Nip10Tag` rejects the shape as an
///   invalid marker (see `thread_tree::nip22_parent_e_tag_id`), so without
///   this the parent would miss the reply count entirely.
/// * `q`-tag citations attribute to every requested id they cite as
///   `quote: true` (counted as reshares), skipping ids already in the
///   reply set and the event itself (self-quote guard).
///
/// When `requested_ids` is empty the first e tag is returned with
/// `quote: false` (the `fetch_trending_interactions` caller).
pub(crate) fn attribute_referenced_events(
    event: &Event,
    requested_ids: &HashSet<String>,
) -> Vec<ReferencedEvent> {
    // NIP-25: a reaction event MAY carry ancestor `e` tags from the note it
    // reacts to, with the LAST `e` tag naming the reacted-to event. Taking the
    // raw slice also supports 4-element `["e", <id>, <relay>, <pubkey>]` tags
    // that `Nip10Tag` rejects.
    if event.kind == Kind::Reaction {
        let last_e = event.tags.iter().rev().find_map(|tag| {
            let slice = tag.as_slice();
            if slice.first().map(|s| s.as_str()) == Some("e") {
                slice.get(1).and_then(|v| EventId::from_hex(v.as_str()).ok())
            } else {
                None
            }
        });
        return match last_e {
            Some(id) if requested_ids.is_empty() || requested_ids.contains(&id.to_hex()) => {
                vec![ReferencedEvent { id, quote: false }]
            }
            _ => Vec::new(),
        };
    }

    let mut certain: Vec<EventId> = Vec::new();
    let mut uncertain: Vec<EventId> = Vec::new();
    let mut upper_e: Vec<EventId> = Vec::new();
    let mut quotes: Vec<EventId> = Vec::new();
    let mut first_e: Option<EventId> = None;

    for tag in event.tags.iter() {
        if let Ok(Nip10Tag::Event { id, marker, .. }) = Nip10Tag::try_from(tag) {
            if first_e.is_none() {
                first_e = Some(id);
            }
            // Pure mentions are neither replies nor roots.
            if crate::utils::parsing::thread_tree::tag_marker_is_mention(tag) {
                continue;
            }
            match marker {
                Some(_) => certain.push(id),
                None => uncertain.push(id),
            }
            continue;
        }
        let slice = tag.as_slice();
        match slice.first().map(|s| s.as_str()) {
            // NIP-22: kind-1111 comments may anchor the thread root via an
            // uppercase `E` tag when no lowercase `e` parent is present.
            Some("E") if event.kind == Kind::Comment => {
                if let Some(id) = slice
                    .get(1)
                    .and_then(|v| EventId::from_hex(v.as_str()).ok())
                {
                    upper_e.push(id);
                }
            }
            // NIP-22: the lowercase `e` parent tag may carry the parent
            // author's pubkey in slot 4 (`["e", <id>, <relay>, <pubkey>]`),
            // which `Nip10Tag` rejects as an invalid marker. Resolve it via
            // the NIP-22 codec so the parent — not just the `E` root —
            // gets the reply count. CERTAIN (R5 review): the parent is an
            // explicit reference per NIP-22, so it survives the
            // certain-wins discard, is exempt from q-subtraction, and only
            // a comment that q-cites its own parent still counts it once —
            // as a reply (the `seen` dedup below makes reply win over
            // quote — the certain set is never subtracted).
            Some("e") if event.kind == Kind::Comment => {
                if let Some(id) =
                    crate::utils::parsing::thread_tree::nip22_parent_e_tag_id(tag)
                {
                    certain.push(id);
                }
            }
            // NIP-18 quote citations.
            Some("q") => {
                if let Some(id) = slice
                    .get(1)
                    .and_then(|v| EventId::from_hex(v.as_str()).ok())
                {
                    quotes.push(id);
                }
            }
            _ => {}
        }
    }

    // Trending-style caller passes an empty anchor set: first e tag wins
    // (same behavior as `extract_referenced_event`).
    if requested_ids.is_empty() {
        return first_e
            .map(|id| vec![ReferencedEvent { id, quote: false }])
            .unwrap_or_default();
    }

    let requested = |id: &EventId| requested_ids.contains(&id.to_hex());
    certain.retain(|id| requested(id));
    uncertain.retain(|id| requested(id));
    upper_e.retain(|id| requested(id));
    let quoted: Vec<EventId> = quotes.iter().filter(|id| requested(id)).copied().collect();

    let mut reply_set = if !certain.is_empty() {
        certain
    } else {
        // q-citations subtract only from the positional fallback.
        uncertain
            .into_iter()
            .filter(|id| !quoted.contains(id))
            .collect()
    };
    reply_set.extend(upper_e);

    let mut out: Vec<ReferencedEvent> = Vec::new();
    let mut seen: HashSet<EventId> = HashSet::new();
    for id in reply_set {
        if seen.insert(id) {
            out.push(ReferencedEvent { id, quote: false });
        }
    }
    for id in quoted {
        if id == event.id || !seen.insert(id) {
            continue;
        }
        out.push(ReferencedEvent { id, quote: true });
    }
    out
}

/// Accumulates candidate `kind:9322` Scruple Tip events per `(event_key, recipient_pubkey)`
/// so batch/local-DB aggregation can run full Appendix E commitment (`cm`) deduplication,
/// `locktime == 0` enforcement, and cached `kind:10022` `ScrupleTipConfig` verification
/// without blocking feeds on mint HTTP.
#[derive(Default)]
pub(super) struct ScrupleTipAccumulator {
    by_target_and_recipient: HashMap<(String, String), Vec<Event>>,
}

impl ScrupleTipAccumulator {
    pub(super) fn record(&mut self, event_key: &str, recipient_pubkey: &str, event: &Event) {
        self.by_target_and_recipient
            .entry((event_key.to_string(), recipient_pubkey.to_string()))
            .or_default()
            .push(event.clone());
    }

    pub(super) fn finalize_into(
        self,
        counts_map: &mut HashMap<String, InteractionCounts>,
        current_user_pk: Option<nostr::key::PublicKey>,
    ) {
        self.finalize_with_verifiers(
            counts_map,
            current_user_pk,
            cached_scruple_tip_config,
            scruple_tip_commitment_verified,
        );
    }

    pub(super) fn finalize_with_verifiers<F, V>(
        self,
        counts_map: &mut HashMap<String, InteractionCounts>,
        current_user_pk: Option<nostr::key::PublicKey>,
        lookup_config: F,
        commitment_verified: V,
    ) where
        F: Fn(&str) -> Option<nostrblue_protocol::scruple_tips::ScrupleTipConfig>,
        V: Fn(&[u8; 32]) -> bool,
    {
        for ((event_key, recipient_pk), tip_events) in self.by_target_and_recipient {
            // Fail closed matching NIP-57: never display Scruple tip totals unless
            // the recipient's `kind:10022` config is primed AND every counted note
            // commitment has passed federation verification (suppresses forged tips,
            // including on `playstore`).
            let Some(cfg) = lookup_config(&recipient_pk) else {
                #[cfg(feature = "scruple")]
                crate::stores::scruple::queue_tip_config_request(recipient_pk.clone());
                continue;
            };
            let tally = nostrblue_protocol::scruple_tips::collect_verified_tips(&tip_events, &cfg);
            if tally.tip_count == 0 {
                continue;
            }
            let verified_cms: HashSet<[u8; 32]> = tally
                .unique_commitments
                .iter()
                .copied()
                .filter(|cm| commitment_verified(cm))
                .collect();
            #[cfg(feature = "scruple")]
            if verified_cms.len() < tally.unique_commitments.len() {
                let pairs: Vec<(Event, nostrblue_protocol::scruple_tips::ScrupleTipConfig)> =
                    tip_events.iter().map(|ev| (ev.clone(), cfg.clone())).collect();
                crate::stores::scruple::enqueue_mode2_tip_verification(&pairs);
            }
            if verified_cms.is_empty() {
                continue;
            }
            let attributed_set: HashSet<&str> = tally
                .attributed_event_ids
                .iter()
                .map(String::as_str)
                .collect();
            let mut verified_grains = 0u64;
            let mut verified_event_ids: HashSet<String> = HashSet::new();
            let mut seen_cms: HashSet<[u8; 32]> = HashSet::new();
            for ev in &tip_events {
                let ev_id = ev.id.to_hex();
                if !attributed_set.contains(ev_id.as_str()) {
                    continue;
                }
                let Ok(parsed) = nostrblue_protocol::scruple_tips::parse_tip_event(ev) else {
                    continue;
                };
                for note in &parsed.token.notes {
                    let Ok(cm) = note.commitment(&parsed.token.fed_id) else {
                        continue;
                    };
                    if verified_cms.contains(&cm) && seen_cms.insert(cm) {
                        verified_grains = verified_grains.saturating_add(note.amount);
                        verified_event_ids.insert(ev_id.clone());
                    }
                }
            }
            if verified_event_ids.is_empty() || verified_grains == 0 {
                continue;
            }
            let counts = counts_map.entry(event_key).or_default();
            counts.scruple_tips += verified_event_ids.len();
            counts.scruple_tip_grains = counts
                .scruple_tip_grains
                .saturating_add(verified_grains);
            if let Some(me) = current_user_pk
                && tip_events
                    .iter()
                    .any(|ev| ev.pubkey == me && verified_event_ids.contains(&ev.id.to_hex()))
            {
                counts.user_scruple_tipped = Some(true);
            }
        }
    }
}

fn scruple_tip_commitment_verified(cm: &[u8; 32]) -> bool {
    #[cfg(feature = "scruple")]
    {
        crate::stores::scruple::is_tip_commitment_verified(cm)
    }
    #[cfg(not(feature = "scruple"))]
    {
        let _ = cm;
        false
    }
}

fn cached_scruple_tip_config(
    recipient_pk: &str,
) -> Option<nostrblue_protocol::scruple_tips::ScrupleTipConfig> {
    #[cfg(feature = "scruple")]
    {
        crate::stores::scruple::peek_tip_config(recipient_pk)
    }
    #[cfg(not(feature = "scruple"))]
    {
        let _ = recipient_pk;
        None
    }
}

/// Verify a single live-streamed `kind:9322` Scruple Tip event fail-closed
/// against primed `kind:10022` config, federation commitment verification,
/// `locktime == 0`, and stream-scoped commitment (`cm`) deduplication.
///
/// Tracks `(event_id, attributed: bool)` per `cm` (`P1-7`) so an attacker's unattributed
/// live-streamed copy can be superseded by the real sender's `salt`-attributed event without
/// double-counting grains! Returns verified newly-counted grains, or `None`.
pub(crate) fn verify_live_scruple_tip(
    event: &Event,
    recipient_pk: &str,
    seen_commitments: &mut HashMap<[u8; 32], (String, bool)>,
) -> Option<u64> {
    let parsed = nostrblue_protocol::scruple_tips::parse_tip_event(event).ok()?;
    let Some(cfg) = cached_scruple_tip_config(recipient_pk) else {
        #[cfg(feature = "scruple")]
        crate::stores::scruple::queue_tip_config_request(recipient_pk.to_string());
        return None;
    };
    let tally = nostrblue_protocol::scruple_tips::collect_verified_tips(
        std::slice::from_ref(event),
        &cfg,
    );
    if tally.tip_count == 0 {
        return None;
    }
    let valid_cms: HashSet<[u8; 32]> = tally
        .unique_commitments
        .iter()
        .copied()
        .filter(scruple_tip_commitment_verified)
        .collect();
    #[cfg(feature = "scruple")]
    if valid_cms.len() < tally.unique_commitments.len() {
        crate::stores::scruple::enqueue_mode2_tip_verification(&[(event.clone(), cfg)]);
    }
    if valid_cms.is_empty() {
        return None;
    }
    let ev_id = event.id.to_hex();
    let is_attributed = !tally.attributed_event_ids.is_empty();
    let mut new_grains = 0u64;
    let mut saw_new_note = false;
    for note in &parsed.token.notes {
        let Ok(cm) = note.commitment(&parsed.token.fed_id) else {
            continue;
        };
        if !valid_cms.contains(&cm) {
            continue;
        }
        match seen_commitments.get(&cm) {
            None => {
                seen_commitments.insert(cm, (ev_id.clone(), is_attributed));
                new_grains = new_grains.saturating_add(note.amount);
                saw_new_note = true;
            }
            Some((_, prev_attributed)) if !*prev_attributed && is_attributed => {
                // Upgrade attribution record to the authentic `salt`-attributed event without
                // double-counting the note's grains!
                seen_commitments.insert(cm, (ev_id.clone(), true));
            }
            Some(_) => {}
        }
    }
    saw_new_note.then_some(new_grains)
}

/// Accumulates candidate Bitcoin Cash tip events (`kind:9323` and legacy `kind:9735`
/// `#bch-tip`) per `(event_key, recipient_pubkey)` for fail-closed Fulcrum on-chain
/// verification and strict `(txid, vout)` deduplication.
#[derive(Default)]
pub(super) struct BchTipAccumulator {
    by_target_and_recipient: HashMap<(String, String), Vec<Event>>,
}

impl BchTipAccumulator {
    pub(super) fn record(&mut self, event_key: &str, recipient_pubkey: &str, event: &Event) {
        self.by_target_and_recipient
            .entry((event_key.to_string(), recipient_pubkey.to_string()))
            .or_default()
            .push(event.clone());
    }

    pub(super) fn finalize_into(
        self,
        counts_map: &mut HashMap<String, InteractionCounts>,
        current_user_pk: Option<nostr::key::PublicKey>,
    ) {
        self.finalize_with_verifiers(
            counts_map,
            current_user_pk,
            cached_bch_recipient_addresses,
            cached_bch_verified_tip,
        );
    }

    pub(super) fn finalize_with_verifiers<A, V>(
        self,
        counts_map: &mut HashMap<String, InteractionCounts>,
        current_user_pk: Option<nostr::key::PublicKey>,
        lookup_addresses: A,
        lookup_verified: V,
    ) where
        A: Fn(&str) -> Vec<String>,
        V: Fn(&str, &str, Option<&str>) -> Option<(u32, u64, bool)>,
    {
        // Global per-batch `(txid, vout)` deduplication so dual-published `kind:9323` +
        // legacy `kind:9735` `#bch-tip` or cross-note replays never double-count.
        let mut seen_outpoints: HashSet<(String, u32)> = HashSet::new();

        for ((event_key, recipient_pk), tip_events) in self.by_target_and_recipient {
            let addrs = lookup_addresses(&recipient_pk);
            if addrs.is_empty() {
                #[cfg(feature = "bch")]
                {
                    crate::stores::bch::park_tip_events_awaiting_address(
                        &recipient_pk,
                        &tip_events,
                    );
                    crate::stores::bch::queue_bch_address_request(recipient_pk.clone());
                }
                continue;
            }

            #[cfg(feature = "bch")]
            let mut unverified_to_enqueue: Vec<(Event, Vec<String>)> = Vec::new();

            let mut verified_count = 0usize;
            let mut verified_sats = 0u64;
            let mut user_tipped = false;

            for ev in &tip_events {
                let Ok(parsed) = nostrblue_protocol::bch_tips::parse_bch_tip_event(ev) else {
                    continue;
                };
                if parsed.target_event_id.as_deref() != Some(event_key.as_str()) {
                    continue;
                }
                if !parsed.recipient_pubkey.eq_ignore_ascii_case(&recipient_pk) {
                    continue;
                }
                let txid_lower = parsed.txid.to_ascii_lowercase();
                let Some((vout, actual_paid_sats, dsproof_detected)) =
                    lookup_verified(&txid_lower, &recipient_pk, Some(&event_key))
                else {
                    #[cfg(feature = "bch")]
                    unverified_to_enqueue.push((ev.clone(), addrs.clone()));
                    continue;
                };
                if dsproof_detected
                    || actual_paid_sats < nostrblue_protocol::bch_tips::BCH_DUST_FLOOR_SATS
                {
                    continue;
                }
                // Check user_bch_tipped across duplicate receipts of the same verified outpoint,
                // while counting the on-chain payment strictly ONCE.
                if let Some(me) = current_user_pk
                    && ev.pubkey == me
                {
                    user_tipped = true;
                }
                if seen_outpoints.insert((txid_lower, vout)) {
                    verified_count += 1;
                    verified_sats = verified_sats.saturating_add(actual_paid_sats);
                }
            }

            #[cfg(feature = "bch")]
            if !unverified_to_enqueue.is_empty() {
                crate::stores::bch::enqueue_bch_tip_verification(&unverified_to_enqueue);
            }

            if verified_count == 0 && !user_tipped {
                continue;
            }
            let counts = counts_map.entry(event_key).or_default();
            counts.bch_tips += verified_count;
            counts.bch_tip_sats = counts.bch_tip_sats.saturating_add(verified_sats);
            if user_tipped {
                counts.user_bch_tipped = Some(true);
            }
        }
    }
}

fn cached_bch_recipient_addresses(recipient_pk: &str) -> Vec<String> {
    #[cfg(feature = "bch")]
    {
        let mut addrs = crate::stores::bch::peek_recipient_info(recipient_pk)
            .map(|i| i.addresses)
            .unwrap_or_default();
        if crate::stores::auth_store::get_pubkey()
            .is_some_and(|me| me.eq_ignore_ascii_case(recipient_pk))
        {
            for own in crate::stores::bch::all_own_receive_addresses() {
                if !addrs.iter().any(|a| a.eq_ignore_ascii_case(&own)) {
                    addrs.push(own);
                }
            }
        }
        addrs
    }
    #[cfg(not(feature = "bch"))]
    {
        let _ = recipient_pk;
        Vec::new()
    }
}

fn cached_bch_verified_tip(
    txid: &str,
    recipient_pk: &str,
    target_event_id: Option<&str>,
) -> Option<(u32, u64, bool)> {
    #[cfg(feature = "bch")]
    {
        crate::stores::bch::get_verified_bch_tip(txid, recipient_pk, target_event_id)
            .map(|r| (r.vout, r.paid_sats, false))
    }
    #[cfg(not(feature = "bch"))]
    {
        let _ = (txid, recipient_pk, target_event_id);
        None
    }
}

/// Verify a single live-streamed BCH tip event (`kind:9323` or legacy `kind:9735` `#bch-tip`)
/// fail-closed against cached recipient CashAddrs, Fulcrum verification, and stream-scoped
/// `(txid, vout)` deduplication. Returns verified `actual_paid_sats`, or `None`.
pub(crate) fn verify_live_bch_tip(
    event: &Event,
    recipient_pk: &str,
    seen_outpoints: &mut HashSet<(String, u32)>,
) -> Option<u64> {
    let parsed = nostrblue_protocol::bch_tips::parse_bch_tip_event(event).ok()?;
    if !parsed.recipient_pubkey.eq_ignore_ascii_case(recipient_pk) {
        return None;
    }
    let addrs = cached_bch_recipient_addresses(recipient_pk);
    if addrs.is_empty() {
        #[cfg(feature = "bch")]
        {
            crate::stores::bch::park_tip_events_awaiting_address(
                recipient_pk,
                std::slice::from_ref(event),
            );
            crate::stores::bch::queue_bch_address_request(recipient_pk.to_string());
        }
        return None;
    }
    let txid_lower = parsed.txid.to_ascii_lowercase();
    let Some((vout, actual_paid_sats, dsproof_detected)) =
        cached_bch_verified_tip(&txid_lower, recipient_pk, parsed.target_event_id.as_deref())
    else {
        #[cfg(feature = "bch")]
        crate::stores::bch::enqueue_bch_tip_verification(&[(event.clone(), addrs)]);
        return None;
    };
    if dsproof_detected || actual_paid_sats < nostrblue_protocol::bch_tips::BCH_DUST_FLOOR_SATS {
        return None;
    }
    if seen_outpoints.insert((txid_lower, vout)) {
        Some(actual_paid_sats)
    } else {
        None
    }
}

/// Accumulates fail-closed verified NIP-B1 (`kind:9736`) BOLT12 zap events,
/// binds each zap's offer strictly against the recipient's published `kind:10058`
/// offer list, and deduplicates strictly by `payment_hash_hex`.
#[derive(Default)]
pub(super) struct Bolt12ZapAccumulator {
    verified: Vec<(String, VerifiedBolt12Zap)>,
}

impl Bolt12ZapAccumulator {
    pub(super) fn record(
        &mut self,
        event_key: &str,
        event: &Event,
        allowed_zap_recipients: &[nostr::key::PublicKey],
    ) {
        if allowed_zap_recipients.is_empty() {
            return;
        }
        let Ok(verified) = verify_bolt12_zap_event(event) else {
            return;
        };
        if !verified.offer_crypto_bound {
            return;
        }
        if verified.target_event_id.as_deref() != Some(event_key) {
            return;
        }
        if !allowed_zap_recipients
            .iter()
            .any(|pk| pk.to_hex() == verified.recipient_pubkey)
        {
            return;
        }
        self.verified.push((event_key.to_string(), verified));
    }

    pub(super) fn finalize_into(
        self,
        counts_map: &mut HashMap<String, InteractionCounts>,
        current_user_pk: Option<nostr::key::PublicKey>,
    ) {
        self.finalize_with_offer_lookup(counts_map, current_user_pk, |recipient_pk, offer| {
            let binding = bolt12_store::check_recipient_offer_binding(recipient_pk, offer);
            match binding {
                Bolt12OfferBinding::Pending => {
                    bolt12_store::request_bolt12_offers_resolution(recipient_pk);
                }
                Bolt12OfferBinding::Unbound
                    if bolt12_store::fresh_cached_bolt12_offers(recipient_pk).is_none() =>
                {
                    bolt12_store::request_bolt12_offers_resolution(recipient_pk);
                }
                _ => {}
            }
            binding
        });
    }

    pub(super) fn finalize_with_offer_lookup<F>(
        self,
        counts_map: &mut HashMap<String, InteractionCounts>,
        current_user_pk: Option<nostr::key::PublicKey>,
        lookup_binding: F,
    ) where
        F: Fn(&str, &str) -> Bolt12OfferBinding,
    {
        let current_user_hex = current_user_pk.map(|pk| pk.to_hex());
        let mut seen_payment_hashes: HashSet<String> = HashSet::new();
        for (event_key, zap) in self.verified {
            // Fail closed unless the proof is cryptographically bound to the offer AND
            // that exact offer is published in the recipient's `kind:10058` offer list.
            if !zap.offer_crypto_bound
                || lookup_binding(&zap.recipient_pubkey, &zap.offer) != Bolt12OfferBinding::Bound
            {
                continue;
            }
            let hash_key = zap.payment_hash_hex.to_ascii_lowercase();
            let is_me = current_user_hex
                .as_deref()
                .is_some_and(|me| zap.payer_pubkey.as_deref() == Some(me));
            if seen_payment_hashes.insert(hash_key) {
                let sats = zap.amount_msats / 1_000;
                let counts = counts_map.entry(event_key).or_default();
                counts.zaps += 1;
                counts.zap_amount_sats = counts.zap_amount_sats.saturating_add(sats);
                counts.bolt12_zap_sats = counts.bolt12_zap_sats.saturating_add(sats);
                if is_me {
                    counts.user_zapped = Some(true);
                }
            } else if is_me {
                counts_map.entry(event_key).or_default().user_zapped = Some(true);
            }
        }
    }
}

/// Verify a single live-streamed NIP-B1 `kind:9736` BOLT12 zap fail-closed,
/// binding strictly to `target_event_id`, `allowed_recipients`, recipient's
/// published `kind:10058` offer list, and deduplicating by `payment_hash_hex`.
/// Returns `(amount_sats, payer_pubkey)` on first observation.
pub(crate) fn verify_live_bolt12_zap(
    event: &Event,
    target_event_id: &str,
    allowed_recipients: &[nostr::key::PublicKey],
    seen_payment_hashes: &mut HashSet<String>,
) -> Option<(u64, Option<String>)> {
    if allowed_recipients.is_empty() {
        return None;
    }
    let verified = verify_bolt12_zap_event(event).ok()?;
    if !verified.offer_crypto_bound {
        return None;
    }
    if verified.target_event_id.as_deref() != Some(target_event_id) {
        return None;
    }
    if !allowed_recipients
        .iter()
        .any(|pk| pk.to_hex() == verified.recipient_pubkey)
    {
        return None;
    }
    match bolt12_store::check_recipient_offer_binding(&verified.recipient_pubkey, &verified.offer) {
        Bolt12OfferBinding::Bound => {}
        Bolt12OfferBinding::Pending => {
            bolt12_store::request_bolt12_offers_resolution(&verified.recipient_pubkey);
            return None;
        }
        Bolt12OfferBinding::Unbound => {
            if bolt12_store::fresh_cached_bolt12_offers(&verified.recipient_pubkey).is_none() {
                bolt12_store::request_bolt12_offers_resolution(&verified.recipient_pubkey);
            }
            return None;
        }
    }
    if !seen_payment_hashes.insert(verified.payment_hash_hex.to_ascii_lowercase()) {
        return None;
    }
    Some((verified.amount_msats / 1_000, verified.payer_pubkey))
}

/// Accumulates candidate NIP-BC (`kind:8333`) on-chain BTC zap events for fail-closed
/// Esplora verification, strict global `(txid, vout)` deduplication across notes,
/// and exclusion of unconfirmed (`Pending`) transactions from confirmed totals.
#[derive(Default)]
pub(super) struct OnchainZapAccumulator {
    candidates: Vec<(String, Event)>,
}

impl OnchainZapAccumulator {
    pub(super) fn record(
        &mut self,
        event_key: &str,
        event: &Event,
        allowed_zap_recipients: &[nostr::key::PublicKey],
    ) {
        if allowed_zap_recipients.is_empty() {
            return;
        }
        let Ok(parsed) = parse_onchain_zap_event(event) else {
            return;
        };
        if parsed.target_event_id.as_deref() != Some(event_key) {
            return;
        }
        if !allowed_zap_recipients
            .iter()
            .any(|pk| pk.to_hex() == parsed.recipient_pubkey)
        {
            return;
        }
        self.candidates.push((event_key.to_string(), event.clone()));
    }

    pub(super) fn finalize_into(
        self,
        counts_map: &mut HashMap<String, InteractionCounts>,
        current_user_pk: Option<nostr::key::PublicKey>,
        preverified: &HashMap<EventId, VerifiedOnchainZap>,
    ) {
        self.finalize_with_verifier(counts_map, current_user_pk, |ev| {
            preverified
                .get(&ev.id)
                .cloned()
                .or_else(|| OnchainZapVerifier::peek_verified(ev))
        });
    }

    pub(super) fn finalize_with_verifier<V>(
        mut self,
        counts_map: &mut HashMap<String, InteractionCounts>,
        current_user_pk: Option<nostr::key::PublicKey>,
        lookup_verified: V,
    ) where
        V: Fn(&Event) -> Option<VerifiedOnchainZap>,
    {
        // Deterministic canonical winner selection (earliest `created_at`, tie-broken by
        // lowest `event.id`) so global `(txid, vout)` attribution does not depend on relay order.
        self.candidates.sort_compact_by(|(_, a), (_, b)| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.id.cmp(&b.id))
        });

        let current_user_hex = current_user_pk.map(|pk| pk.to_hex());
        // Global per-batch `(txid, vout) -> winning target_event_key` map matching
        // `BchTipAccumulator` so one on-chain tx output cannot replay across notes.
        let mut seen_outpoints: HashMap<(String, u32), String> = HashMap::new();
        for (event_key, ev) in self.candidates {
            let Some(verified) = lookup_verified(&ev) else {
                continue;
            };
            // Strictly exclude unconfirmed (`Pending`) transactions from confirmed totals.
            if !verified.status.is_confirmed() {
                continue;
            }
            let mut claimed_sats = 0u64;
            let mut same_target_duplicate = false;
            for &(vout, val_sats) in &verified.matched_vouts {
                let op_key = onchain_zap_outpoint_key(&verified.txid, vout);
                match seen_outpoints.get(&op_key) {
                    None => {
                        seen_outpoints.insert(op_key, event_key.clone());
                        claimed_sats = claimed_sats.saturating_add(val_sats);
                    }
                    Some(owner_target) if owner_target == &event_key => {
                        same_target_duplicate = true;
                    }
                    Some(_) => {}
                }
            }
            let is_me = current_user_hex
                .as_deref()
                .is_some_and(|me| verified.sender_pubkey.eq_ignore_ascii_case(me));
            if claimed_sats > 0 {
                let counts = counts_map.entry(event_key).or_default();
                counts.zaps += 1;
                counts.zap_amount_sats = counts.zap_amount_sats.saturating_add(claimed_sats);
                counts.onchain_zap_sats = counts.onchain_zap_sats.saturating_add(claimed_sats);
                if is_me {
                    counts.user_zapped = Some(true);
                }
            } else if same_target_duplicate && is_me {
                counts_map.entry(event_key).or_default().user_zapped = Some(true);
            }
        }
    }
}

/// Bind and globally deduplicate an Esplora-verified live-streamed NIP-BC `kind:8333` zap
/// by `(txid, vout)` across notes (stored as `(txid_lower, vout.to_string())` in `seen_outpoints`).
///
/// Only [`OnchainZapStatus::Confirmed`] contributes to counts; `Pending` returns `None`.
pub(crate) fn record_live_onchain_zap(
    verified: &VerifiedOnchainZap,
    target_event_id: &str,
    allowed_recipients: &[nostr::key::PublicKey],
    seen_outpoints: &mut HashSet<(String, String)>,
) -> Option<(u64, String)> {
    if allowed_recipients.is_empty() {
        return None;
    }
    if verified.target_event_id.as_deref() != Some(target_event_id) {
        return None;
    }
    if !allowed_recipients
        .iter()
        .any(|pk| pk.to_hex() == verified.recipient_pubkey)
    {
        return None;
    }
    if !verified.status.is_confirmed() {
        return None;
    }
    let txid_lower = verified.txid.trim().to_ascii_lowercase();
    let mut claimed_sats = 0u64;
    for &(vout, val_sats) in &verified.matched_vouts {
        if seen_outpoints.insert((txid_lower.clone(), vout.to_string())) {
            claimed_sats = claimed_sats.saturating_add(val_sats);
        }
    }
    (claimed_sats > 0).then(|| (claimed_sats, verified.sender_pubkey.clone()))
}

/// Apply one interaction event's effect on a single attributed anchor's
/// counts row. Shared by the batch backfill, the negentropy sync and the
/// local-DB count paths so their semantics cannot drift.
///
/// Callers must pass events in descending `created_at` order (newest first) so
/// `reactions_seen` keeps each author's latest NIP-25 reaction per anchor and
/// deduplicates repeated likes or superseded `+`/`-` reactions.
#[allow(clippy::too_many_arguments)]
pub(super) fn apply_count_for_reference(
    event: &Event,
    is_quote: bool,
    counts: &mut InteractionCounts,
    reactions_seen: &mut HashSet<(String, nostr::key::PublicKey)>,
    scruple_tips: &mut ScrupleTipAccumulator,
    bch_tips: &mut BchTipAccumulator,
    bolt12_zaps: &mut Bolt12ZapAccumulator,
    onchain_zaps: &mut OnchainZapAccumulator,
    event_key: &str,
    current_user_pk: Option<nostr::key::PublicKey>,
    allowed_zap_recipients: &[nostr::key::PublicKey],
) {
    let is_current_user = current_user_pk.is_some_and(|pk| event.pubkey == pk);
    if is_quote {
        // NIP-18 q-tag quote: a reshare, never a reply (the
        // quote rule). No user-state: undoing a quote means deleting the note.
        counts.reposts += 1;
        return;
    }
    match event.kind {
        kind if is_reply_kind(kind) => counts.replies += 1,
        Kind::Reaction => {
            if !reactions_seen.insert((event_key.to_string(), event.pubkey)) {
                return;
            }
            let content = event.content.trim();
            if content != "-" {
                counts.likes += 1;
            }
            if is_current_user {
                if content == "-" {
                    counts.user_liked = Some(false);
                    counts.user_reaction = None;
                    counts.user_reaction_url = None;
                } else {
                    counts.user_liked = Some(true);
                    counts.user_reaction = Some(content.to_string());
                    if content.starts_with(':') && content.ends_with(':') && content.len() > 2 {
                        let shortcode = &content[1..content.len() - 1];
                        let emoji_url = event.tags.iter().find_map(|tag| {
                            let tag_slice = tag.as_slice();
                            if tag_slice.len() >= 3
                                && tag_slice.first().map(|s| s.as_str()) == Some("emoji")
                                && tag_slice.get(1).map(|s| s.as_str()) == Some(shortcode)
                            {
                                tag_slice.get(2).map(|s| s.to_string())
                            } else {
                                None
                            }
                        });
                        counts.user_reaction_url = emoji_url;
                    } else {
                        counts.user_reaction_url = None;
                    }
                }
            }
        }
        Kind::Repost | Kind::GenericRepost => {
            counts.reposts += 1;
            if is_current_user {
                counts.user_reposted = Some(true);
                counts.user_repost_id = Some(event.id.to_hex());
            }
        }
        Kind::ZapReceipt => {
            // Legacy BCH ecosystem tips reuse kind:9735 with `["t", "bch-tip"]` and NO `bolt11`.
            // Route them strictly to `BchTipAccumulator` so they NEVER contaminate Lightning zaps!
            if nostrblue_protocol::bch_tips::is_legacy_bch_tip_event(event) {
                if !allowed_zap_recipients.is_empty()
                    && let Ok(parsed) = nostrblue_protocol::bch_tips::parse_bch_tip_event(event)
                    && parsed.target_event_id.as_deref() == Some(event_key)
                    && allowed_zap_recipients
                        .iter()
                        .any(|pk| pk.to_hex() == parsed.recipient_pubkey)
                {
                    bch_tips.record(event_key, &parsed.recipient_pubkey, event);
                }
                return;
            }
            // The receipt's zap request must reference the note being counted
            // AND pay one of its legitimate recipients (author or NIP-57 zap split).
            // Fails closed when `allowed_zap_recipients` is empty.
            let target = EventId::parse(event_key).ok();
            if let Some(zap) =
                verified_zap_for_recipients(event, target.as_ref(), allowed_zap_recipients)
            {
                counts.zaps += 1;
                counts.zap_amount_sats += zap.amount_sats();
                if zap.sender.is_some_and(|sender| current_user_pk == Some(sender)) {
                    counts.user_zapped = Some(true);
                }
            }
        }
        Kind::Custom(k) if k == KIND_BOLT12_ZAP => {
            bolt12_zaps.record(event_key, event, allowed_zap_recipients);
        }
        Kind::Custom(k) if k == KIND_ONCHAIN_ZAP => {
            onchain_zaps.record(event_key, event, allowed_zap_recipients);
        }
        Kind::Custom(k) if k == nostrblue_protocol::scruple_tips::KIND_SCRUPLE_TIP => {
            // Collect per `(event_key, recipient_pubkey)` for Appendix E commitment
            // deduplication, locktime==0 enforcement, and cached kind:10022 verification.
            // Fails closed when `allowed_zap_recipients` is empty.
            if !allowed_zap_recipients.is_empty()
                && let Ok(parsed) = nostrblue_protocol::scruple_tips::parse_tip_event(event)
                && parsed.target_event_id.as_deref() == Some(event_key)
                && allowed_zap_recipients
                    .iter()
                    .any(|pk| pk.to_hex() == parsed.recipient_pubkey)
            {
                scruple_tips.record(event_key, &parsed.recipient_pubkey, event);
            }
        }
        Kind::Custom(k) if k == nostrblue_protocol::bch_tips::KIND_BCH_TIP => {
            if !allowed_zap_recipients.is_empty()
                && let Ok(parsed) = nostrblue_protocol::bch_tips::parse_bch_tip_event(event)
                && parsed.target_event_id.as_deref() == Some(event_key)
                && allowed_zap_recipients
                    .iter()
                    .any(|pk| pk.to_hex() == parsed.recipient_pubkey)
            {
                bch_tips.record(event_key, &parsed.recipient_pubkey, event);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;
    use super::super::onchain_zap_verify::verify_esplora_tx_json;
    use nostr::event::{EventBuilder, FinalizeEvent};
    use nostr::key::Keys;
    use nostr::types::Timestamp;
    use nostrblue_protocol::nips::nip_bc::{
        build_onchain_zap_event_builder, derive_nostr_taproot_script_pubkey, OnchainZapParams,
    };

    #[test]
    fn onchain_zap_accumulator_and_live_helper_dedup_globally_by_txid_vout_across_notes() {
        let author = Keys::generate();
        let author_b = Keys::generate();
        let payer = Keys::generate();
        let author_hex = author.public_key().to_hex();
        let author_b_hex = author_b.public_key().to_hex();

        let note_a = EventBuilder::new(Kind::TextNote, "note A")
            .finalize(&author)
            .unwrap();
        let note_b = EventBuilder::new(Kind::TextNote, "note B")
            .finalize(&author)
            .unwrap();
        let note_c = EventBuilder::new(Kind::TextNote, "note C")
            .finalize(&author_b)
            .unwrap();
        let note_a_hex = note_a.id.to_hex();
        let note_b_hex = note_b.id.to_hex();
        let note_c_hex = note_c.id.to_hex();

        let txid = "7".repeat(64);
        // Earliest event targets note_a; attacker/sender replays the SAME txid on note_b!
        let ev_a = build_onchain_zap_event_builder(&OnchainZapParams {
            txid: &txid,
            recipient_pubkey: &author_hex,
            amount_sats: 21_000,
            target_event_id: Some(&note_a_hex),
            target_relay_hint: None,
            target_coordinate: None,
            block_height: None,
            spv_block_hash: None,
            spv_proof_hex: None,
            comment: "legit",
        })
        .unwrap()
        .custom_created_at(Timestamp::from(1_700_000_010))
        .finalize(&payer)
        .unwrap();

        let ev_b_replay = build_onchain_zap_event_builder(&OnchainZapParams {
            txid: &txid,
            recipient_pubkey: &author_hex,
            amount_sats: 21_000,
            target_event_id: Some(&note_b_hex),
            target_relay_hint: None,
            target_coordinate: None,
            block_height: None,
            spv_block_hash: None,
            spv_proof_hex: None,
            comment: "replayed across note B",
        })
        .unwrap()
        .custom_created_at(Timestamp::from(1_700_000_020))
        .finalize(&payer)
        .unwrap();

        // Separate vout=1 in the same batched tx pays author_b on note_c -> MUST count!
        let ev_c_batched = build_onchain_zap_event_builder(&OnchainZapParams {
            txid: &txid,
            recipient_pubkey: &author_b_hex,
            amount_sats: 30_000,
            target_event_id: Some(&note_c_hex),
            target_relay_hint: None,
            target_coordinate: None,
            block_height: None,
            spv_block_hash: None,
            spv_proof_hex: None,
            comment: "distinct vout",
        })
        .unwrap()
        .custom_created_at(Timestamp::from(1_700_000_030))
        .finalize(&payer)
        .unwrap();

        let spk_a = hex::encode(derive_nostr_taproot_script_pubkey(&author_hex).unwrap());
        let spk_b = hex::encode(derive_nostr_taproot_script_pubkey(&author_b_hex).unwrap());
        let tx_json = serde_json::json!({
            "txid": txid,
            "vout": [
                { "scriptpubkey": spk_a, "value": 21_000 },
                { "scriptpubkey": spk_b, "value": 30_000 }
            ],
            "status": { "confirmed": true, "block_height": 880_000 }
        });

        // Feed ev_b_replay BEFORE ev_a to prove canonical earliest-timestamp ordering wins!
        let mut acc = OnchainZapAccumulator::default();
        acc.record(&note_b_hex, &ev_b_replay, &[author.public_key()]);
        acc.record(&note_a_hex, &ev_a, &[author.public_key()]);
        acc.record(&note_c_hex, &ev_c_batched, &[author_b.public_key()]);

        let mut counts_map: HashMap<String, InteractionCounts> = HashMap::new();
        acc.finalize_with_verifier(&mut counts_map, Some(payer.public_key()), |ev| {
            let receipt = parse_onchain_zap_event(ev).ok()?;
            verify_esplora_tx_json(&receipt, &tx_json, Some(880_003)).ok()
        });

        let ca = counts_map.get(&note_a_hex).expect("canonical winner note_a counted");
        assert_eq!(ca.zaps, 1);
        assert_eq!(ca.onchain_zap_sats, 21_000);
        assert_eq!(ca.user_zapped, Some(true));
        assert!(
            !counts_map.contains_key(&note_b_hex),
            "cross-note replay of (txid, vout=0) on note_b must credit 0 zaps and 0 sats"
        );
        let cc = counts_map.get(&note_c_hex).expect("distinct vout=1 note_c counted");
        assert_eq!(cc.zaps, 1);
        assert_eq!(cc.onchain_zap_sats, 30_000);

        // Live helper must likewise block cross-note replay of (txid, vout=0) while allowing (txid, vout=1).
        let va = verify_esplora_tx_json(
            &parse_onchain_zap_event(&ev_a).unwrap(),
            &tx_json,
            Some(880_003),
        )
        .unwrap();
        let vb = verify_esplora_tx_json(
            &parse_onchain_zap_event(&ev_b_replay).unwrap(),
            &tx_json,
            Some(880_003),
        )
        .unwrap();
        let vc = verify_esplora_tx_json(
            &parse_onchain_zap_event(&ev_c_batched).unwrap(),
            &tx_json,
            Some(880_003),
        )
        .unwrap();

        let mut live_seen: HashSet<(String, String)> = HashSet::new();
        assert_eq!(
            record_live_onchain_zap(&va, &note_a_hex, &[author.public_key()], &mut live_seen),
            Some((21_000, payer.public_key().to_hex()))
        );
        assert_eq!(
            record_live_onchain_zap(&vb, &note_b_hex, &[author.public_key()], &mut live_seen),
            None,
            "live helper must reject cross-note replay of same (txid, vout=0)"
        );
        assert_eq!(
            record_live_onchain_zap(&vc, &note_c_hex, &[author_b.public_key()], &mut live_seen),
            Some((30_000, payer.public_key().to_hex()))
        );
    }

    #[test]
    fn bolt12_zap_accumulator_fails_closed_when_offer_not_bound_in_kind_10058() {
        let recipient_hex = Keys::generate().public_key().to_hex();
        let payer_hex = Keys::generate().public_key().to_hex();
        let note_hex = "a".repeat(64);
        let offer = "lno1pgx9getnwss8vetrw3hhyuckyypwa3eyt44h6txtxquqh7lz5djge4afgfjn7k4rgrkuag0jsd5xvxg".to_string();

        let sample_zap = VerifiedBolt12Zap {
            event_id: "b".repeat(64),
            payment_hash_hex: "c".repeat(64),
            recipient_pubkey: recipient_hex.clone(),
            payer_pubkey: Some(payer_hex.clone()),
            amount_msats: 42_000,
            target_event_id: Some(note_hex.clone()),
            target_coordinate: None,
            comment: "hi".to_string(),
            offer: offer.clone(),
            offer_crypto_bound: true,
            created_at: 1_700_000_000,
        };

        // 1. Pending (kind:10058 not cached) -> fails closed (0 sats).
        let mut counts_pending = HashMap::new();
        Bolt12ZapAccumulator {
            verified: vec![(note_hex.clone(), sample_zap.clone())],
        }
        .finalize_with_offer_lookup(&mut counts_pending, None, |_, _| Bolt12OfferBinding::Pending);
        assert!(counts_pending.is_empty());

        // 2. Unbound (attacker self-signed offer not in recipient's kind:10058) -> fails closed (0 sats).
        let mut counts_unbound = HashMap::new();
        Bolt12ZapAccumulator {
            verified: vec![(note_hex.clone(), sample_zap.clone())],
        }
        .finalize_with_offer_lookup(&mut counts_unbound, None, |_, _| Bolt12OfferBinding::Unbound);
        assert!(counts_unbound.is_empty());

        // 3. Bound in recipient's kind:10058 -> credits accurately.
        let mut counts_bound = HashMap::new();
        Bolt12ZapAccumulator {
            verified: vec![(note_hex.clone(), sample_zap)],
        }
        .finalize_with_offer_lookup(&mut counts_bound, None, |r, o| {
            if r == recipient_hex && o == offer {
                Bolt12OfferBinding::Bound
            } else {
                Bolt12OfferBinding::Unbound
            }
        });
        let c = counts_bound.get(&note_hex).expect("bound bolt12 zap counted");
        assert_eq!(c.zaps, 1);
        assert_eq!(c.zap_amount_sats, 42);
        assert_eq!(c.bolt12_zap_sats, 42);
    }
}

