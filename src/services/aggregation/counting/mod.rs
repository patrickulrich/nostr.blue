//! Interaction counting, NIP-45 fallback, zap verification, and local DB folding.

use nostr::prelude::Kind;

mod attribution;
mod batch;
mod fetch;
mod local_db;
mod nip45;
pub mod onchain_zap_verify;
mod zap_polls;
mod zap_verify;
#[cfg(test)]
mod tests;

pub(crate) use attribution::{
    record_live_onchain_zap, verify_live_bch_tip, verify_live_bolt12_zap, verify_live_scruple_tip,
};
pub(super) use attribution::attribute_referenced_events;
pub use onchain_zap_verify::{
    is_onchain_zap_verification_enabled, OnchainZapStatus, OnchainZapVerifier,
};
#[cfg(test)]
pub use onchain_zap_verify::verify_esplora_tx_json;
pub use batch::{
    fetch_interaction_counts_batch, fetch_interaction_counts_batch_first_load,
    fetch_interaction_counts_batch_micro, fetch_interaction_counts_batch_partitioned,
    fetch_interaction_counts_batch_without_zaps, flush_paginated_interaction_counts,
    InteractionCountsBatch,
};
pub use local_db::fetch_local_db_counts;
pub use nip45::get_counts_with_count_fallback;
pub use zap_polls::{
    fetch_zap_poll_votes, fetch_zap_poll_votes_batch, invalidate_zap_poll_cache, ZapPollVoteReport,
};
#[cfg(test)]
pub use zap_verify::verified_zap_for_coordinate;
pub use zap_verify::{
    allowed_zap_recipients, extract_zap_amount_for_recipient, prime_zap_recipient_keys_filtered,
    prime_zap_recipient_pubkeys, resolve_coordinate_zap_recipients,
    verified_zap_for_coordinate_map, verified_zap_for_coordinate_recipients,
    verified_zap_for_profile, verified_zap_for_recipients, verified_zap_sent_by, verified_zap_to,
    verified_zap_with_comment_for_coordinate,
};

pub(super) const MAX_RELAY_LIMIT: usize = 5_000;
/// Relay-side counts backfill burst bounds (v2 boot-stall plan) — shared by
/// the boot/interaction entry points (`fetch_interaction_counts_batch` and
/// the first-load variant) so no caller can regress to unbounded pagination.
/// The 0.45 SDK parses + verifies every fetched event on the main thread
/// with no yield point inside a page; uncapped pagination pulled 233-449
/// events (observed) onto the main thread during boot. 200/page × 2 pages ×
/// 300 total bounds the contiguous burst; truncated counts converge via the
/// live stream. The zap-receipts path uses its own dedicated bounds (see
/// `fetch_zap_receipt_counts`) sized for single popular notes.
pub(super) const INTERACTION_BACKFILL_PAGE_LIMIT: usize = 200;
pub(super) const INTERACTION_BACKFILL_MAX_PAGES: usize = 2;
pub(super) const INTERACTION_BACKFILL_MAX_TOTAL: usize = 300;

/// Zap-receipts backfill bounds: receipts for a single popular note reach
/// the thousands, so the shared boot bounds (300) are too tight — but the
/// previous `usize::MAX` unbounded pagination contradicted the burst-bound
/// invariant above. 1000/page × 3 pages × 2500 total keeps the worst-case
/// parse+verify burst bounded while still counting large zaps.
pub(super) const ZAP_PAGE_LIMIT: usize = 1_000;
pub(super) const ZAP_MAX_PAGES: usize = 3;
pub(super) const ZAP_MAX_TOTAL: usize = 2_500;

/// Pagination count-flush bounds (3c-3): tighter than the shared backfill
/// caps because the scroll-triggered flush runs while the user is
/// reading. Every fetched event costs JSON parse + unconditional
/// schnorr verify + IndexedDB save on the single wasm thread (SDK 0.45.4
/// `verify_and_cache`, no skip knob), and `page_limit` applies PER RELAY
/// in the targeted fast fetch (page × ~8 relays raw before dedup) — the
/// shared 200/page cap observed 300-351 events per page-batch and 2-4s
/// main-thread stalls mid-scroll. 100/page × 2 × 150 halved that; 3c-7
/// halved again to 50/page × 2 × 100 after the single-flight re-measure:
/// span stacking was gone (max 2 open count_fetch spans) but the one big
/// coalesced round (66 anchors, ≤150 events) parsing beside a coincident
/// micro batch still blocked the loop 2-3s at scroll pauses. Truncated
/// counts converge via the live stream (no bulk-fetch at all —
/// local DB + live stream).
pub(super) const INTERACTION_PAGINATION_PAGE_LIMIT: usize = 50;
pub(super) const INTERACTION_PAGINATION_MAX_PAGES: usize = 2;
pub(super) const INTERACTION_PAGINATION_MAX_TOTAL: usize = 100;

/// Single source of truth for the relay backfill burst bounds (see the
/// consts above). Shared by all counts entry points so the paths cannot
/// drift apart.
pub(crate) fn interaction_backfill_limits() -> (usize, usize, usize) {
    (
        INTERACTION_BACKFILL_PAGE_LIMIT,
        INTERACTION_BACKFILL_MAX_PAGES,
        INTERACTION_BACKFILL_MAX_TOTAL,
    )
}

/// Single source of truth for the zap-receipts bounds (see consts above).
pub(crate) fn zap_backfill_limits() -> (usize, usize, usize) {
    (ZAP_PAGE_LIMIT, ZAP_MAX_PAGES, ZAP_MAX_TOTAL)
}

/// Burst bounds for the idle-deferred pagination count flush (3c-2/3c-3).
/// See [`INTERACTION_PAGINATION_PAGE_LIMIT`] for why these sit below the
/// shared backfill caps.
pub(crate) fn interaction_pagination_limits() -> (usize, usize, usize) {
    (
        INTERACTION_PAGINATION_PAGE_LIMIT,
        INTERACTION_PAGINATION_MAX_PAGES,
        INTERACTION_PAGINATION_MAX_TOTAL,
    )
}

/// Phase 2 escalation switch — FLIPPED (v2 boot-stail plan, pre-authorized):
/// the first-load bulk backfill is disabled entirely — the local-first model,
/// where counts come from the local DB (`fetch_local_db_counts` counts each
/// kind via db.count) plus the live since-now stream and nothing is
/// bulk-fetched at paint time. The `98630372` smoke traced the boot burst to
/// the ALL-kinds paths (global interaction processor / refresh fallback),
/// which are now burst-bounded by `interaction_backfill_limits`; this const
/// closes the remaining first-load path.
pub const COUNTS_FIRST_LOAD_BACKFILL: bool = false;
/// Full kind set (replies included) — pagination, polls and AI-tool
/// callers. Kind 16 (NIP-18 generic repost) is included alongside kind 6
/// and counted as a repost: reshares of non-text notes
/// only exist as kind 16, so excluding it under-counts reshares.
pub(super) const ALL_COUNT_KINDS: [Kind; 11] = [
    Kind::TextNote,
    Kind::Comment,
    Kind::Reaction,
    Kind::Repost,
    Kind::GenericRepost,
    Kind::ZapReceipt,
    Kind::Custom(nostrblue_protocol::nips::nip_b1::KIND_BOLT12_ZAP),
    Kind::Custom(nostrblue_protocol::nips::nip_bc::KIND_ONCHAIN_ZAP),
    Kind::Custom(nostrblue_protocol::scruple_tips::KIND_SCRUPLE_TIP),
    Kind::Custom(nostrblue_protocol::bch_tips::KIND_BCH_TIP),
    Kind::Custom(1010),
];
/// Trimmed kind set for the first-load backfill: TextNote/Comment (reply
/// bodies — the heavy payloads) are dropped; reply counts remain served by
/// the local DB (`fetch_local_db_counts` counts them via db.count) and the
/// live stream (which subscribes to all kinds).
pub(super) const FIRST_LOAD_COUNT_KINDS: [Kind; 9] = [
    Kind::Reaction,
    Kind::Repost,
    Kind::GenericRepost,
    Kind::ZapReceipt,
    Kind::Custom(nostrblue_protocol::nips::nip_b1::KIND_BOLT12_ZAP),
    Kind::Custom(nostrblue_protocol::nips::nip_bc::KIND_ONCHAIN_ZAP),
    Kind::Custom(nostrblue_protocol::scruple_tips::KIND_SCRUPLE_TIP),
    Kind::Custom(nostrblue_protocol::bch_tips::KIND_BCH_TIP),
    Kind::Custom(1010),
];
/// Kind set excluding kind-9735 zap receipts: used by `/polls` for zap polls
/// whose verified zap totals come from `fetch_zap_poll_votes_batch`, avoiding
/// a duplicate kind-9735 fetch while still counting replies, reposts, and
/// reactions.
pub(super) const NON_ZAP_COUNT_KINDS: [Kind; 6] = [
    Kind::TextNote,
    Kind::Comment,
    Kind::Reaction,
    Kind::Repost,
    Kind::GenericRepost,
    Kind::Custom(1010),
];
pub(super) const INTERACTION_EVENT_BATCH_SIZE: usize = 100;

