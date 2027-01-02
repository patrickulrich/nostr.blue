//! Marketplace Feed Pipeline: Live Relay Catalogs, Local FTS, Per-Relay Freshness,
//! NIP-40 Expiration & NIP-09 Tombstone Filtering (without `#k` blind spots),
//! Shared Merchant Payout Capabilities (`0` / `10019` / `10022` / `10133`),
//! Progressive Streaming Search, Viewport Review Micro-Batching, and Seller Studio
//! NIP-77 Negentropy Sync.

use nostrblue_protocol::CompactSortExt;
use super::*;
use crate::stores::event_cache::{self, CoordinateKey};
use crate::stores::nostr_client::fetching::PerRelayFetchReport;
use crate::stores::nostr_client::RelayPageOutcome;
use crate::utils::nip99::Product;
use nostrblue_protocol::nip99_commerce::{DeletionCandidate, ProductDeletionIndex};

/// Validate a Lightning payment target (`lud16` `name@domain.tld` or `lud06` bech32 `lnurl1...`).
pub fn is_valid_lightning_target(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    crate::utils::nips::nipa3::method_for("lightning").is_some_and(|m| m.validate(trimmed))
}

/// Parsed merchant payout capabilities across Kind-0 metadata (`lud16`, `lud06`,
/// `bch_address`, `scruple_address`), Cashu NIP-61 (`kind:10019`), Scruple Tip Config
/// (`kind:10022`), and NIP-A3 payment targets (`kind:10133`).
///
/// Resolved using strict NIP-01 replaceable newest-wins ordering
/// `(created_at, Reverse(event_id))` over signature-verified events.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MerchantPayoutCapabilities {
    /// Valid `lud16` Lightning Address from newest Kind-0 (or cached metadata fallback).
    pub lud16: Option<String>,
    /// Valid `lud06` LNURL-pay bech32 string from newest Kind-0 (or cached metadata fallback).
    pub lud06: Option<String>,
    /// Best validated Lightning target (`lud16`, fallback `lud06`, fallback NIP-A3 `lightning`).
    pub lightning_target: Option<String>,
    /// True when any valid Lightning payout target (`lud16`, `lud06`, or NIP-A3 `lightning`) is published.
    pub has_lightning: bool,
    /// True when newest `kind:10019` advertises both a non-empty `mint` and `pubkey` tag.
    pub has_cashu_10019: bool,
    /// True when newest `kind:10133` advertises a valid NIP-A3 `bitcoincash` CashAddr.
    pub has_bch_10133: bool,
    /// True when newest Kind-0 advertises a valid `bch_address` / `bch` / `bitcoincash` CashAddr.
    pub has_bch_profile: bool,
    /// True when merchant advertises any valid Bitcoin Cash payout target (`10133` or Kind-0).
    pub has_bch: bool,
    /// True when newest `kind:10022` parses as a valid Scruple eCash tip configuration.
    pub has_scruple_10022: bool,
    /// True when newest `kind:10133` advertises a valid Scruple L1 Bech32m address.
    pub has_scruple_10133: bool,
    /// True when newest Kind-0 advertises a valid Scruple L1 address.
    pub has_scruple_profile: bool,
    /// True when merchant advertises any valid Scruple payout target (`10022`, `10133`, or Kind-0).
    pub has_scruple: bool,
    /// True when newest `kind:10133` advertises a valid mainnet Spark address.
    pub has_spark_10133: bool,
    /// True when newest `kind:10133` advertises a valid non-BCH rail (`lightning`, `spark`, or `scruple`).
    pub has_other_10133: bool,
}

impl MerchantPayoutCapabilities {
    /// True if at least one published payout rail (`0`, `10019`, `10022`, or `10133`) is valid.
    pub fn any_published(&self) -> bool {
        self.has_lightning
            || self.has_cashu_10019
            || self.has_bch
            || self.has_scruple
            || self.has_spark_10133
            || self.has_other_10133
    }

    /// True if any published non-Kind-0 payout config (`10019`, `10022`, or `10133`) is valid.
    pub fn any_published_config_event(&self) -> bool {
        self.has_cashu_10019
            || self.has_bch_10133
            || self.has_scruple_10022
            || self.has_scruple_10133
            || self.has_spark_10133
            || self.has_other_10133
    }
}

/// Shared NIP-01 newest-wins (`(created_at, Reverse(event_id))`) payout capability parser
/// for Storefront badges, Seller Studio readiness, and checkout authority verification.
///
/// Correctly maps:
/// - `kind:0` → `lud16`, `lud06`, `bch_address`, `scruple_address`
/// - `kind:10019` → Cashu NIP-61 (`mint` + `pubkey`)
/// - `kind:10022` → Scruple Tip Config (`scruple_tips::parse_tip_config`)
/// - `kind:10133` → NIP-A3 payment targets (`bitcoincash`, `scruple`, `lightning`, `spark`)
pub fn parse_merchant_payout_capabilities(
    events: &[NostrEvent],
    fallback_metadata: Option<&nostr::nips::nip01::Metadata>,
) -> MerchantPayoutCapabilities {
    let newest_of = |kind_num: u16| -> Option<&NostrEvent> {
        events
            .iter()
            .filter(|e| e.kind.as_u16() == kind_num && e.verify().is_ok())
            .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)))
    };

    let (lud16, lud06, has_bch_profile, has_scruple_profile) =
        if let Some(ev0) = newest_of(0) {
            let parsed_json = serde_json::from_str::<serde_json::Value>(&ev0.content).ok();
            let lud16 = parsed_json
                .as_ref()
                .and_then(|v| v.get("lud16"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| is_valid_lightning_target(s))
                .map(str::to_string);
            let lud06 = parsed_json
                .as_ref()
                .and_then(|v| v.get("lud06"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| is_valid_lightning_target(s))
                .map(str::to_string);
            let has_bch = parsed_json
                .as_ref()
                .and_then(|v| {
                    ["bch_address", "bch", "bitcoincash"]
                        .iter()
                        .find_map(|k| v.get(*k).and_then(|val| val.as_str()))
                })
                .is_some_and(nostrblue_protocol::bch_tips::is_valid_cashaddr);
            let has_scruple =
                nostrblue_protocol::scruple_tips::parse_kind0_scruple_fields(&ev0.content)
                    .l1_address
                    .is_some();
            (lud16, lud06, has_bch, has_scruple)
        } else if let Some(meta) = fallback_metadata {
            let lud16 = meta
                .lud16
                .as_deref()
                .map(str::trim)
                .filter(|s| is_valid_lightning_target(s))
                .map(str::to_string);
            let lud06 = meta
                .lud06
                .as_deref()
                .map(str::trim)
                .filter(|s| is_valid_lightning_target(s))
                .map(str::to_string);
            let has_bch = ["bch_address", "bch", "bitcoincash"]
                .iter()
                .find_map(|k| meta.custom.get(*k).and_then(|v| v.as_str()))
                .is_some_and(nostrblue_protocol::bch_tips::is_valid_cashaddr);
            let has_scruple = ["scruple_address", "xsl_address", "scruple", "xsl"]
                .iter()
                .find_map(|k| meta.custom.get(*k).and_then(|v| v.as_str()))
                .is_some_and(nostrblue_protocol::scruple_tips::is_valid_scruple_l1_address);
            (lud16, lud06, has_bch, has_scruple)
        } else {
            (None, None, false, false)
        };

    let has_cashu_10019 = newest_of(10_019).is_some_and(|ev| {
        let has_mint = ev.tags.iter().any(|t| {
            let s = t.as_slice();
            s.first().map(String::as_str) == Some("mint")
                && s.get(1).is_some_and(|v| !v.trim().is_empty())
        });
        let has_pubkey = ev.tags.iter().any(|t| {
            let s = t.as_slice();
            s.first().map(String::as_str) == Some("pubkey")
                && s.get(1).is_some_and(|v| !v.trim().is_empty())
        });
        has_mint && has_pubkey
    });

    let has_scruple_10022 = newest_of(10_022)
        .is_some_and(|ev| nostrblue_protocol::scruple_tips::parse_tip_config(ev).is_ok());

    let mut has_bch_10133 = false;
    let mut has_scruple_10133 = false;
    let mut has_spark_10133 = false;
    let mut lightning_10133: Option<String> = None;
    if let Some(ev_10133) = newest_of(10_133) {
        let targets = crate::utils::nips::nipa3::parse_payto_targets(ev_10133);
        has_bch_10133 = targets.iter().any(|t| {
            t.payto_type == "bitcoincash"
                && nostrblue_protocol::bch_tips::is_valid_cashaddr(&t.address)
        });
        has_scruple_10133 = targets.iter().any(|t| {
            t.payto_type == "scruple"
                && nostrblue_protocol::scruple_tips::is_valid_scruple_l1_address(&t.address)
        });
        has_spark_10133 = targets.iter().any(|t| {
            t.payto_type == "spark"
                && nostrblue_protocol::spark_uri::is_valid_mainnet_spark_address(&t.address)
        });
        lightning_10133 = targets
            .iter()
            .find(|t| t.payto_type == "lightning" && is_valid_lightning_target(&t.address))
            .map(|t| t.address.trim().to_string());
    }
    let has_other_10133 = lightning_10133.is_some() || has_spark_10133 || has_scruple_10133;

    let lightning_target = lud16
        .clone()
        .or_else(|| lud06.clone())
        .or(lightning_10133);
    let has_lightning = lightning_target.is_some();
    let has_bch = has_bch_10133 || has_bch_profile;
    let has_scruple = has_scruple_10022 || has_scruple_10133 || has_scruple_profile;

    MerchantPayoutCapabilities {
        lud16,
        lud06,
        lightning_target,
        has_lightning,
        has_cashu_10019,
        has_bch_10133,
        has_bch_profile,
        has_bch,
        has_scruple_10022,
        has_scruple_10133,
        has_scruple_profile,
        has_scruple,
        has_spark_10133,
        has_other_10133,
    }
}

async fn collect_commerce_read_relays(
    client: &Client,
    extra_urls: &[String],
) -> Vec<nostr::types::url::RelayUrl> {
    let mut target_urls: Vec<nostr::types::url::RelayUrl> = Vec::new();
    let marketplace_urls =
        crate::stores::relay::specialty::ensure_marketplace_relays_connected(client).await;
    for url_str in marketplace_urls
        .into_iter()
        .chain(extra_urls.iter().cloned())
    {
        if let Ok(u) = nostr::types::url::RelayUrl::parse(&url_str)
            && !target_urls.contains(&u)
        {
            target_urls.push(u);
        }
    }
    for (url, relay) in client.relays().all().await {
        if relay.capabilities().has_read() && !target_urls.contains(&url) {
            target_urls.push(url);
        }
    }
    target_urls
}

/// Fetch live merchant payout capabilities across general READ relays, the merchant's
/// NIP-65 write relays, marketplace relays, DISCOVERY indexers (for live Kind-0 and
/// Kind-10133), and the local SDK DB. Also updates `profiles` cache if a newer Kind-0
/// arrives so storefront/studio views never stay pinned to a 24h-stale cached profile.
pub async fn fetch_merchant_payout_capabilities(pubkey_hex: &str) -> MerchantPayoutCapabilities {
    let pk = match PublicKey::from_bech32(pubkey_hex).or_else(|_| PublicKey::from_hex(pubkey_hex)) {
        Ok(pk) => pk,
        Err(_) => return MerchantPayoutCapabilities::default(),
    };
    let canonical_hex = pk.to_hex();
    let cached_meta = crate::stores::profiles::get_profile(&canonical_hex);
    let Some(client) = nostr_client::get_client() else {
        return parse_merchant_payout_capabilities(&[], cached_meta.as_ref());
    };

    let config_filter = Filter::new()
        .author(pk)
        .kinds([
            Kind::Metadata,
            Kind::Custom(10_019),
            Kind::Custom(10_022),
            Kind::Custom(10_133),
        ])
        .limit(20);
    let indexer_filter = Filter::new()
        .author(pk)
        .kinds([Kind::Metadata, Kind::Custom(10_133)])
        .limit(6);

    let merchant_write_urls = crate::stores::relay::coverage::resolve_user_relays(
        &canonical_hex,
        crate::stores::relay::coverage::RelayPurpose::Write,
    )
    .await;
    let ephemeral_guard =
        crate::stores::relay::coverage::connect_ephemeral_relays_guarded(
            &client,
            &merchant_write_urls,
        )
        .await;

    let target_urls = collect_commerce_read_relays(&client, &ephemeral_guard.connected).await;
    let targets: Vec<_> = target_urls
        .into_iter()
        .map(|u| (u, vec![config_filter.clone()]))
        .collect();

    let (relay_report, indexer_res, db_res) = futures::join!(
        nostr_client::fetch_events_per_relay_report(&client, targets, Duration::from_secs(6)),
        crate::stores::relay::nip65::fetch_events_from_indexers(
            &client,
            indexer_filter,
            Duration::from_secs(4),
        ),
        nostr_client::query_db_with_client(&client, config_filter),
    );
    ephemeral_guard.cleanup().await;

    let mut by_id: HashMap<EventId, NostrEvent> = HashMap::new();
    for ev in relay_report.all_events_deduped() {
        by_id.insert(ev.id, ev);
    }
    if let Ok(idx_events) = indexer_res {
        for ev in idx_events {
            by_id.insert(ev.id, ev);
        }
    }
    if let Ok(db_events) = db_res {
        for ev in db_events {
            by_id.entry(ev.id).or_insert(ev);
        }
    }

    let merged: Vec<NostrEvent> = by_id.into_values().collect();
    if !merged.is_empty() {
        event_cache::warm_events_from_db(&merged);
        if let Some(newest_kind0) = merged
            .iter()
            .filter(|e| e.kind == Kind::Metadata && e.verify().is_ok())
            .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)))
        {
            crate::stores::profiles::upsert_profile_from_event(newest_kind0);
        }
    }

    let refreshed_meta = crate::stores::profiles::get_profile(&canonical_hex).or(cached_meta);
    parse_merchant_payout_capabilities(&merged, refreshed_meta.as_ref())
}

fn is_newer_product_revision(candidate: &Product, existing: &Product) -> bool {
    super::is_newer_replaceable(
        candidate.created_at,
        &candidate.event_id,
        existing.created_at,
        &existing.event_id,
    )
}

fn evict_deleted_product_coordinate(coord: &str) {
    let key = super::normalize_shop_coord(coord);
    if dioxus::core::Runtime::try_current().is_some() {
        PRODUCTS_STORE.resolve().remove_entry(&key);
    }
    let mut cache = PRODUCTS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let matching_naddrs: Vec<String> = cache
        .iter()
        .filter(|(_, p)| super::normalize_shop_coord(&p.coordinate) == key)
        .map(|(naddr, _)| naddr.clone())
        .collect();
    for naddr in matching_naddrs {
        cache.pop(&naddr);
    }
}

fn product_deletion_candidate(event: &NostrEvent) -> DeletionCandidate {
    let author_pubkey = event.pubkey.to_hex().to_ascii_lowercase();
    let coordinate = event
        .tags
        .identifier()
        .map(|d| format!("{}:{author_pubkey}:{d}", event.kind.as_u16()));
    DeletionCandidate {
        event_id: event.id.to_hex().to_ascii_lowercase(),
        author_pubkey,
        coordinate,
        created_at: event.created_at.as_secs(),
    }
}

/// Honest relay-coverage telemetry captured from `fetch_events_per_relay_report`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShopRelayFreshness {
    pub total_relays: usize,
    pub eose_relays: usize,
    pub timed_out_relays: usize,
    pub closed_relays: usize,
    pub disconnected_relays: usize,
    pub fetched_at: u64,
    pub is_partial: bool,
}

impl ShopRelayFreshness {
    pub fn from_report(report: &PerRelayFetchReport, now: u64) -> Self {
        let total = report.relays.len();
        let mut eose = 0;
        let mut timed_out = 0;
        let mut closed = 0;
        let mut disconnected = 0;
        for r in &report.relays {
            match r.outcome {
                RelayPageOutcome::Eose => eose += 1,
                RelayPageOutcome::Timeout => timed_out += 1,
                RelayPageOutcome::Closed(_) => closed += 1,
                RelayPageOutcome::Disconnected => disconnected += 1,
            }
        }
        Self {
            total_relays: total,
            eose_relays: eose,
            timed_out_relays: timed_out,
            closed_relays: closed,
            disconnected_relays: disconnected,
            fetched_at: now,
            is_partial: total > 0 && eose < total,
        }
    }

    pub fn status_label(&self) -> String {
        if self.total_relays == 0 {
            "Cached".to_string()
        } else if self.eose_relays == self.total_relays {
            format!("Live ({}/{})", self.eose_relays, self.total_relays)
        } else if self.eose_relays > 0 {
            format!("Partial ({}/{})", self.eose_relays, self.total_relays)
        } else {
            "Stale".to_string()
        }
    }
}

/// Paginated browse response with freshness telemetry and next cursor.
#[derive(Clone, Debug, Default)]
pub struct ShopBrowsePageResult {
    pub products: Vec<Product>,
    #[allow(dead_code)]
    pub freshness: ShopRelayFreshness,
    pub oldest_ts: Option<u64>,
    pub has_more: bool,
}

/// Latest marketplace browse relay-freshness snapshot (cleared on logout).
pub static SHOP_RELAY_FRESHNESS: GlobalSignal<Option<ShopRelayFreshness>> =
    GlobalSignal::new(|| None);

/// Hydrate cached NIP-09 `kind 5` tombstones from the local SDK DB into central
/// `event_cache` WITHOUT filtering on optional `#k` tags (so `#a`-only and `#e`-only
/// NIP-09 deletions are never missed on `nostr-ndb` or `nostr-sqlite`).
pub async fn hydrate_commerce_deletions_from_db() {
    let Some(client) = nostr_client::get_client() else {
        return;
    };
    let filter = Filter::new().kind(Kind::EventDeletion).limit(2_000);
    if let Ok(events) = nostr_client::query_db_with_client(&client, filter).await
        && !events.is_empty()
    {
        event_cache::warm_events_from_db(&events);
        log::debug!(
            "Hydrated {} NIP-09 deletion events into event_cache",
            events.len()
        );
    }
}

/// Fetch live NIP-09 `kind 5` deletions for `authors` across `target_urls`
/// (`marketplace_urls ∪ general READ relays`) and the local SDK DB WITHOUT requiring
/// an optional `#k` tag filter, warming `event_cache` and returning a verified
/// [`ProductDeletionIndex`].
pub async fn fetch_commerce_deletions_for_authors(
    client: &Client,
    target_urls: &[nostr::types::url::RelayUrl],
    authors: &[PublicKey],
) -> ProductDeletionIndex {
    if authors.is_empty() {
        return ProductDeletionIndex::new();
    }
    let mut unique_authors: Vec<PublicKey> = Vec::with_capacity(authors.len());
    let mut seen: HashSet<PublicKey> = HashSet::with_capacity(authors.len());
    for pk in authors {
        if seen.insert(*pk) {
            unique_authors.push(*pk);
        }
    }

    let filters: Vec<Filter> = unique_authors
        .chunks(50)
        .map(|chunk| {
            Filter::new()
                .kind(Kind::EventDeletion)
                .authors(chunk.iter().copied())
                .limit(500)
        })
        .collect();

    let mut by_id: HashMap<EventId, NostrEvent> = HashMap::new();

    if !target_urls.is_empty() {
        let targets: Vec<_> = target_urls
            .iter()
            .cloned()
            .map(|u| (u, filters.clone()))
            .collect();
        let report =
            nostr_client::fetch_events_per_relay_report(client, targets, Duration::from_secs(5))
                .await;
        for ev in report.all_events_deduped() {
            if ev.kind == Kind::EventDeletion && ev.verify().is_ok() {
                by_id.insert(ev.id, ev);
            }
        }
    }

    for db_filter in filters {
        if let Ok(db_events) = nostr_client::query_db_with_client(client, db_filter).await {
            for ev in db_events {
                if ev.kind == Kind::EventDeletion && ev.verify().is_ok() {
                    by_id.entry(ev.id).or_insert(ev);
                }
            }
        }
    }

    let del_events: Vec<NostrEvent> = by_id.into_values().collect();
    if !del_events.is_empty() {
        event_cache::warm_events_from_db(&del_events);
    }
    ProductDeletionIndex::from_events(&del_events)
}

/// Check whether a signed commerce event is live (not NIP-40 expired, not NIP-09
/// deleted by `e` or `a` tag, and author not NIP-62 vanished).
pub fn is_event_live_commerce(event: &NostrEvent, now_secs_val: u64) -> bool {
    if nostrblue_protocol::event::is_event_expired_at(event, now_secs_val) {
        return false;
    }
    if event_cache::is_event_deleted_peek(&event.id, &event.pubkey) {
        return false;
    }
    if event_cache::is_author_vanished_peek(&event.pubkey, event.created_at.as_secs()) {
        return false;
    }
    if let Some(d_tag) = event.tags.identifier() {
        let key = CoordinateKey::new(event.kind.as_u16(), event.pubkey, d_tag);
        if event_cache::is_coordinate_deleted_peek(&key, event.created_at.as_secs()) {
            return false;
        }
    }
    true
}

/// Untracked check whether a parsed `Product` has a verified tombstone in `event_cache`.
pub fn is_product_deleted_in_cache(product: &Product) -> bool {
    let Ok(author) = PublicKey::from_hex(&product.pubkey) else {
        return false;
    };
    if let Ok(eid) = EventId::from_hex(&product.event_id)
        && event_cache::is_event_deleted_peek(&eid, &author)
    {
        return true;
    }
    if event_cache::is_author_vanished_peek(&author, product.created_at) {
        return true;
    }
    let key = CoordinateKey::new(KIND_PRODUCT, author, &product.d_tag);
    event_cache::is_coordinate_deleted_peek(&key, product.created_at)
}

/// Fetch a merchant's live Kind-30402 catalog together with their NIP-09 Kind-5 deletions
/// (without `#k` filter) across `marketplace_urls ∪ merchant NIP-65 write relays ∪ READ pool`.
/// Never short-circuits on stale DB rows so fresh edits and deletions are always honored.
pub async fn fetch_merchant_catalog_live(pubkey_hex: &str, limit: usize) -> Result<Vec<Product>> {
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let pk = PublicKey::from_bech32(pubkey_hex)
        .or_else(|_| PublicKey::from_hex(pubkey_hex))
        .map_err(|e| format!("Invalid merchant pubkey: {e}"))?;
    let canonical_hex = pk.to_hex();

    crate::stores::relay::wait_for_user_relays(
        Duration::from_secs(5),
        "shop::fetch_merchant_catalog_live",
    )
    .await;
    crate::stores::relay::connection::ensure_relays_ready(&client).await;

    let merchant_write_urls = crate::stores::relay::coverage::resolve_user_relays(
        &canonical_hex,
        crate::stores::relay::coverage::RelayPurpose::Write,
    )
    .await;
    let ephemeral_guard =
        crate::stores::relay::coverage::connect_ephemeral_relays_guarded(
            &client,
            &merchant_write_urls,
        )
        .await;
    let target_urls = collect_commerce_read_relays(&client, &ephemeral_guard.connected).await;

    let prod_filter = Filter::new()
        .kind(Kind::Custom(KIND_PRODUCT))
        .author(pk)
        .limit(limit.clamp(20, 400));
    let del_filter = Filter::new()
        .kind(Kind::EventDeletion)
        .author(pk)
        .limit(500);

    let targets: Vec<_> = target_urls
        .into_iter()
        .map(|u| (u, vec![prod_filter.clone(), del_filter.clone()]))
        .collect();

    let (relay_report, db_del_res, db_prod_res) = futures::join!(
        nostr_client::fetch_events_per_relay_report(&client, targets, Duration::from_secs(8)),
        nostr_client::query_db_with_client(&client, del_filter),
        nostr_client::query_db_with_client(&client, prod_filter),
    );
    ephemeral_guard.cleanup().await;

    let mut del_by_id: HashMap<EventId, NostrEvent> = HashMap::new();
    let mut prod_by_id: HashMap<EventId, NostrEvent> = HashMap::new();

    for ev in relay_report.all_events_deduped() {
        if ev.kind == Kind::EventDeletion {
            if ev.verify().is_ok() {
                del_by_id.insert(ev.id, ev);
            }
        } else if ev.kind == Kind::Custom(KIND_PRODUCT) {
            prod_by_id.insert(ev.id, ev);
        }
    }
    if let Ok(db_dels) = db_del_res {
        for ev in db_dels {
            if ev.kind == Kind::EventDeletion && ev.verify().is_ok() {
                del_by_id.entry(ev.id).or_insert(ev);
            }
        }
    }
    if let Ok(db_prods) = db_prod_res {
        for ev in db_prods {
            if ev.kind == Kind::Custom(KIND_PRODUCT) {
                prod_by_id.entry(ev.id).or_insert(ev);
            }
        }
    }

    let del_events: Vec<NostrEvent> = del_by_id.into_values().collect();
    if !del_events.is_empty() {
        event_cache::warm_events_from_db(&del_events);
    }
    let deletion_index = ProductDeletionIndex::from_events(&del_events);

    let prod_events: Vec<NostrEvent> = prod_by_id.into_values().collect();
    if !prod_events.is_empty() {
        event_cache::warm_events_from_db(&prod_events);
    }

    let now = now_secs();
    let mut by_coord: HashMap<String, Product> = HashMap::new();
    for ev in &prod_events {
        let candidate = product_deletion_candidate(ev);
        if !is_event_live_commerce(ev, now) || deletion_index.is_deleted(&candidate) {
            if let Some(ref coord) = candidate.coordinate {
                evict_deleted_product_coordinate(coord);
            }
            continue;
        }
        if let Ok(p) = parse_product(ev) {
            cache_product(p.clone());
            let key = super::normalize_shop_coord(&p.coordinate);
            by_coord
                .entry(key)
                .and_modify(|prev| {
                    if is_newer_product_revision(&p, prev) {
                        *prev = p.clone();
                    }
                })
                .or_insert(p);
        }
    }

    let mut products: Vec<Product> = by_coord.into_values().collect();
    products.sort_compact_by_key(|p| std::cmp::Reverse(p.created_at));
    Ok(products)
}

/// Instant 0ms offline/local Full-Text Search against the local SDK database
/// (`nostr-sqlite` on Web indexes `content` + `title`/`description`/`subject`/`name`
/// tags; `nostr-ndb` on Desktop/Android supports FTS natively).
pub async fn query_local_fts_products(query: &str, limit: usize) -> Result<Vec<Product>> {
    let q = query.trim();
    if q.is_empty() {
        return Ok(Vec::new());
    }
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    hydrate_commerce_deletions_from_db().await;
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_PRODUCT))
        .search(q)
        .limit(limit.clamp(10, 200));
    let now = now_secs();
    let events = nostr_client::query_db_with_client(&client, filter).await?;
    let mut by_coord: HashMap<String, Product> = HashMap::new();
    for ev in events {
        if !is_event_live_commerce(&ev, now) {
            continue;
        }
        if let Ok(p) = parse_product(&ev) {
            cache_product(p.clone());
            let key = super::normalize_shop_coord(&p.coordinate);
            by_coord
                .entry(key)
                .and_modify(|prev| {
                    if is_newer_product_revision(&p, prev) {
                        *prev = p.clone();
                    }
                })
                .or_insert(p);
        }
    }
    let mut out: Vec<Product> = by_coord
        .into_values()
        .filter(|p| p.is_visible())
        .collect();
    out.sort_compact_by_key(|p| std::cmp::Reverse(p.created_at));
    Ok(out)
}

/// Fetch one page of marketplace products across both the READ pool and specialty
/// commerce relays, fetching corresponding NIP-09 Kind-5 deletions (without `#k`
/// restriction) before returning so deleted products never linger in browse grids.
pub async fn fetch_browse_products_page(
    until: Option<u64>,
    limit: usize,
) -> Result<ShopBrowsePageResult> {
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    crate::stores::relay::wait_for_user_relays(
        Duration::from_secs(5),
        "shop::fetch_browse_products_page",
    )
    .await;
    crate::stores::relay::connection::ensure_relays_ready(&client).await;

    let mut filter = Filter::new()
        .kind(Kind::Custom(KIND_PRODUCT))
        .limit(limit.clamp(40, 600));
    if let Some(ts) = until {
        filter = filter.until(Timestamp::from(ts));
    }

    let target_urls = collect_commerce_read_relays(&client, &[]).await;
    let targets: Vec<_> = target_urls
        .iter()
        .cloned()
        .map(|u| (u, vec![filter.clone()]))
        .collect();
    let report =
        nostr_client::fetch_events_per_relay_report(&client, targets, Duration::from_secs(10))
            .await;

    let now = now_secs();
    let freshness = ShopRelayFreshness::from_report(&report, now);
    *SHOP_RELAY_FRESHNESS.write() = Some(freshness.clone());

    let events = report.all_events_deduped();
    event_cache::warm_events_from_db(&events);

    let authors: Vec<PublicKey> = events.iter().map(|ev| ev.pubkey).collect();
    let deletion_index =
        fetch_commerce_deletions_for_authors(&client, &target_urls, &authors).await;

    let mut by_coord: HashMap<String, Product> = HashMap::new();
    let mut oldest_ts: Option<u64> = None;

    for ev in &events {
        let ts = ev.created_at.as_secs();
        oldest_ts = Some(oldest_ts.map_or(ts, |prev| prev.min(ts)));
        let candidate = product_deletion_candidate(ev);
        if !is_event_live_commerce(ev, now) || deletion_index.is_deleted(&candidate) {
            if let Some(ref coord) = candidate.coordinate {
                evict_deleted_product_coordinate(coord);
            }
            continue;
        }
        if let Ok(p) = parse_product(ev) {
            cache_product(p.clone());
            let key = super::normalize_shop_coord(&p.coordinate);
            by_coord
                .entry(key)
                .and_modify(|prev| {
                    if is_newer_product_revision(&p, prev) {
                        *prev = p.clone();
                    }
                })
                .or_insert(p);
        }
    }

    let mut products: Vec<Product> = by_coord.into_values().collect();
    products.sort_compact_by_key(|p| std::cmp::Reverse(p.created_at));
    let has_more = !events.is_empty() && oldest_ts.is_some();

    Ok(ShopBrowsePageResult {
        products,
        freshness,
        oldest_ts,
        has_more,
    })
}

/// Progressive two-phase search:
/// 1. Yields instant 0ms local DB FTS matches via `on_product`.
/// 2. Streams NIP-50 search relay hits concurrently via `nostr_client::streaming::stream_events_from`
///    so fast relays paint results immediately without blocking on slow relays, then reconciles
///    Kind-5 deletions (without `#k` restriction) across commerce + READ relays.
pub async fn stream_search_products<F>(
    query: &str,
    limit: usize,
    mut on_product: F,
) -> Result<Vec<Product>>
where
    F: FnMut(Product),
{
    let q = query.trim();
    if q.is_empty() {
        return Ok(Vec::new());
    }
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let now = now_secs();
    let mut seen: HashMap<String, Product> = HashMap::new();

    // Phase 1: Instant local FTS
    if let Ok(local) = query_local_fts_products(q, limit).await {
        for p in local {
            let key = normalize_shop_coord(&p.coordinate);
            let is_newer = seen
                .get(&key)
                .is_none_or(|prev| is_newer_product_revision(&p, prev));
            if is_newer {
                seen.insert(key, p.clone());
                on_product(p);
            }
        }
    }

    // Phase 2: Concurrent per-relay NIP-50 streaming
    let search_relays: Vec<String> = {
        let configured = crate::stores::relay::SEARCH_RELAYS.read().clone();
        if configured.is_empty() {
            crate::stores::relay::nip65::DEFAULT_SEARCH_RELAYS
                .iter()
                .map(|s| s.to_string())
                .collect()
        } else {
            configured
        }
    };
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_PRODUCT))
        .search(q)
        .limit(limit.clamp(20, 150));

    let targets: Vec<_> = search_relays
        .iter()
        .filter_map(|u| nostr::types::url::RelayUrl::parse(u.as_str()).ok())
        .map(|u| (u, vec![filter.clone()]))
        .collect();

    if !targets.is_empty() {
        let _ = nostr_client::stream_events_from(
            &client,
            crate::stores::subscription_manager::SubTarget::Targeted(targets),
            Duration::from_secs(6),
            |_relay_url, ev| {
                if !is_event_live_commerce(&ev, now) {
                    return;
                }
                event_cache::ingest_event(&ev);
                if let Ok(p) = parse_product(&ev)
                    && p.is_visible()
                {
                    cache_product(p.clone());
                    let key = normalize_shop_coord(&p.coordinate);
                    let is_newer = seen
                        .get(&key)
                        .is_none_or(|prev| is_newer_product_revision(&p, prev));
                    if is_newer {
                        seen.insert(key, p.clone());
                        on_product(p);
                    }
                }
            },
        )
        .await;
    }

    // Reconcile NIP-09 deletions (without `#k` filter) for all returned authors so
    // stale search-relay copies of deleted listings are pruned cleanly.
    if !seen.is_empty() {
        let authors: Vec<PublicKey> = seen
            .values()
            .filter_map(|p| PublicKey::from_hex(&p.pubkey).ok())
            .collect();
        let target_urls = collect_commerce_read_relays(&client, &[]).await;
        let deletion_index =
            fetch_commerce_deletions_for_authors(&client, &target_urls, &authors).await;
        seen.retain(|coord, p| {
            let candidate = DeletionCandidate {
                event_id: p.event_id.to_ascii_lowercase(),
                author_pubkey: p.pubkey.to_ascii_lowercase(),
                coordinate: Some(p.coordinate.clone()),
                created_at: p.created_at,
            };
            let deleted = is_product_deleted_in_cache(p) || deletion_index.is_deleted(&candidate);
            if deleted {
                evict_deleted_product_coordinate(coord);
            }
            !deleted
        });
    }

    let mut all: Vec<Product> = seen.into_values().collect();
    all.sort_compact_by_key(|p| std::cmp::Reverse(p.created_at));
    Ok(all)
}

/// Batched Kind-31555 review hydration used by `ProductCard` `onvisible` micro-batching
/// (`<= 20` coordinates per REQ), querying BOTH specialty marketplace relays and the
/// general READ pool to populate `PRODUCT_REVIEWS_STORE` (O(1) reactive).
pub async fn fetch_reviews_batch(product_coordinates: &[String]) -> Result<usize> {
    if product_coordinates.is_empty() {
        return Ok(0);
    }
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let mut seen_d: HashSet<String> = HashSet::with_capacity(product_coordinates.len());
    let mut all_d_values: Vec<String> = Vec::with_capacity(product_coordinates.len());
    for coord in product_coordinates {
        let clean = coord.trim();
        if !clean.is_empty() {
            let d_val = format!("a:{clean}");
            if seen_d.insert(d_val.clone()) {
                all_d_values.push(d_val);
            }
        }
    }
    if all_d_values.is_empty() {
        return Ok(0);
    }

    let target_urls = collect_commerce_read_relays(&client, &[]).await;
    let mut total_events = 0usize;
    for chunk in all_d_values.chunks(40) {
        let filter = Filter::new()
            .kind(Kind::Custom(KIND_REVIEW))
            .custom_tags(SingleLetterTag::from_char('d').unwrap(), chunk.to_vec())
            .limit(200);
        let events = if !target_urls.is_empty() {
            let targets: Vec<_> = target_urls
                .iter()
                .cloned()
                .map(|u| (u, vec![filter.clone()]))
                .collect();
            nostr_client::fetch_events_per_relay_report(&client, targets, Duration::from_secs(6))
                .await
                .all_events_deduped()
        } else {
            nostr_client::fetch_with_client(
                &client,
                nostr_client::FetchTarget::Auto(vec![filter]),
                nostr_client::FetchProfile::Ui,
            )
            .await
            .map_err(|e| format!("Failed to fetch review batch: {e}"))?
        };
        total_events += events.len();
        cache_review_events(&events);
    }
    Ok(total_events)
}

/// Reconcile the logged-in merchant's catalog (`30402`/`30405`/`30406`/`kind 5`)
/// across their write + commerce relays using NIP-77 Negentropy delta sync
/// (falling back gracefully on relays without NIP-77).
pub async fn sync_my_catalog_negentropy() -> Result<usize> {
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let pubkey = nostr_client::get_cached_pubkey()
        .map_err(|e| format!("Not authenticated: {e}"))?;
    let mut urls: Vec<nostr::types::url::RelayUrl> =
        crate::stores::relay::specialty::ensure_marketplace_relays_connected(&client)
            .await
            .into_iter()
            .filter_map(|u| nostr::types::url::RelayUrl::parse(&u).ok())
            .collect();
    for (url, relay) in client.relays().all().await {
        if relay.capabilities().can_read()
            && (relay.capabilities().has_write() || urls.contains(&url))
            && !crate::stores::relay::nip11_info::is_nip77_unsupported(url.as_str())
            && !urls.contains(&url)
        {
            urls.push(url);
        }
    }
    urls.retain(|u| !crate::stores::relay::nip11_info::is_nip77_unsupported(u.as_str()));
    if urls.is_empty() {
        return Ok(0);
    }
    let filter = Filter::new()
        .author(pubkey)
        .kinds([
            Kind::Custom(KIND_PRODUCT),
            Kind::Custom(KIND_COLLECTION),
            Kind::Custom(KIND_SHIPPING),
            Kind::EventDeletion,
        ]);
    let report = nostr_client::sync_filter_with_relays_deduped(
        &client,
        filter,
        urls,
        nostr_sdk::relay::SyncOptions::default(),
        4,
    )
    .await?;
    for (failed_url, err_msg) in &report.failed {
        let lower = err_msg.to_ascii_lowercase();
        if lower.contains("negentropy")
            || lower.contains("unsupported")
            || lower.contains("not supported")
            || lower.contains("neg-err")
            || lower.contains("unknown message")
        {
            crate::stores::relay::nip11_info::mark_nip77_unsupported(failed_url.as_str());
        }
    }
    hydrate_commerce_deletions_from_db().await;
    Ok(report.received)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent, Tag};
    use nostr::key::Keys;

    #[test]
    fn lightning_target_validator_accepts_lud16_and_lud06_and_rejects_garbage() {
        assert!(is_valid_lightning_target("alice@example.com"));
        assert!(is_valid_lightning_target("lnurl1dp68gurn8ghj7um9wfmxjcm99e3k7mf0v9cxj0m385ekvcenxc6r2c35xvukxefcv5mkvv34x5ekzd3ev56nyd3hxqurzepexejxxepnxscrvwfnv9nxzcn9xq6xyefhvgcxxcmyxymnserxfq5fns"));
        assert!(!is_valid_lightning_target(""));
        assert!(!is_valid_lightning_target("not-a-lightning-address"));
        assert!(!is_valid_lightning_target("alice@localhost"));
        assert!(!is_valid_lightning_target("lnurl1invalid!chars"));
    }

    #[test]
    fn parse_merchant_payout_capabilities_maps_10022_scruple_and_10133_bch_correctly() {
        let keys = Keys::generate();

        // Kind 10022 is Scruple (NOT Bitcoin Cash!).
        let sqi_pk = "ab".repeat(83);
        let ev_10022 = EventBuilder::new(Kind::Custom(10_022), "")
            .tag(Tag::parse(["pubkey", &sqi_pk]).unwrap())
            .tag(
                Tag::parse([
                    "mint",
                    &"11".repeat(32),
                    "https://scruple.grownostr.org",
                ])
                .unwrap(),
            )
            .finalize(&keys)
            .unwrap();
        let scruple_only = parse_merchant_payout_capabilities(&[ev_10022], None);
        assert!(scruple_only.has_scruple_10022);
        assert!(scruple_only.has_scruple);
        assert!(!scruple_only.has_bch);
        assert!(!scruple_only.has_bch_10133);

        // Kind 10133 with bitcoincash CashAddr is Bitcoin Cash (NOT Scruple!).
        let ev_10133 = EventBuilder::new(Kind::Custom(10_133), "")
            .tag(
                Tag::parse([
                    "payto",
                    "bitcoincash",
                    "bitcoincash:qpm2qsznhks23z7629mms6s4cwef74vcwvy22gdx6a",
                ])
                .unwrap(),
            )
            .finalize(&keys)
            .unwrap();
        let bch_only = parse_merchant_payout_capabilities(&[ev_10133], None);
        assert!(bch_only.has_bch_10133);
        assert!(bch_only.has_bch);
        assert!(!bch_only.has_scruple);
        assert!(!bch_only.has_scruple_10022);

        // Kind 0 with lud06 only must still advertise Lightning readiness.
        let ev_0_lud06 = EventBuilder::new(
            Kind::Metadata,
            r#"{"lud06":"lnurl1dp68gurn8ghj7um9wfmxjcm99e3k7mf0v9cxj0m385ekvcenxc6r2c35xvukxefcv5mkvv34x5ekzd3ev56nyd3hxqurzepexejxxepnxscrvwfnv9nxzcn9xq6xyefhvgcxxcmyxymnserxfq5fns"}"#,
        )
        .finalize(&keys)
        .unwrap();
        let ln_caps = parse_merchant_payout_capabilities(&[ev_0_lud06], None);
        assert!(ln_caps.has_lightning);
        assert!(ln_caps.lud16.is_none());
        assert!(ln_caps.lud06.is_some());
    }

    #[test]
    fn parse_merchant_payout_capabilities_uses_nip01_newest_wins_tiebreak() {
        let keys = Keys::generate();
        let ts = Timestamp::from(1_700_000_000u64);

        // Two same-timestamp kind-10019 events: one valid, one empty.
        // NIP-01 requires the lexicographically LOWEST event id to win ties.
        let ev_a = EventBuilder::new(Kind::Custom(10_019), "")
            .custom_created_at(ts)
            .tag(Tag::parse(["mint", "https://mint.example"]).unwrap())
            .tag(Tag::parse(["pubkey", &"aa".repeat(32)]).unwrap())
            .finalize(&keys)
            .unwrap();
        let ev_b = EventBuilder::new(Kind::Custom(10_019), "")
            .custom_created_at(ts)
            .finalize(&keys)
            .unwrap();

        let expected_cashu = ev_a.id < ev_b.id;
        let caps_ab = parse_merchant_payout_capabilities(&[ev_a.clone(), ev_b.clone()], None);
        let caps_ba = parse_merchant_payout_capabilities(&[ev_b, ev_a], None);
        assert_eq!(caps_ab.has_cashu_10019, expected_cashu);
        assert_eq!(caps_ba.has_cashu_10019, expected_cashu);
    }

    #[test]
    fn p2_36_evict_deleted_product_coordinate_preserves_mixed_case_d_tag_distinctness() {
        let keys = Keys::generate();
        let pk = keys.public_key().to_hex();
        let ev_upper = EventBuilder::new(Kind::Custom(KIND_PRODUCT), "Upper")
            .tags([
                Tag::identifier("WidgetA"),
                Tag::custom("title", vec!["Widget A"]),
                Tag::custom("price", vec!["1000", "sats"]),
            ])
            .finalize(&keys)
            .unwrap();
        let ev_lower = EventBuilder::new(Kind::Custom(KIND_PRODUCT), "Lower")
            .tags([
                Tag::identifier("widgeta"),
                Tag::custom("title", vec!["widget a"]),
                Tag::custom("price", vec!["2000", "sats"]),
            ])
            .finalize(&keys)
            .unwrap();

        let p_upper = parse_product(&ev_upper).expect("parse upper");
        let p_lower = parse_product(&ev_lower).expect("parse lower");
        assert_ne!(
            normalize_shop_coord(&p_upper.coordinate),
            normalize_shop_coord(&p_lower.coordinate)
        );

        cache_product(p_upper.clone());
        cache_product(p_lower.clone());
        assert!(get_cached_product_by_coord(&p_upper.coordinate).is_some());
        assert!(get_cached_product_by_coord(&p_lower.coordinate).is_some());

        // Evicting uppercase `WidgetA` (even with uppercase pubkey hex) must evict ONLY `WidgetA`.
        evict_deleted_product_coordinate(&format!(
            "{KIND_PRODUCT}:{}:WidgetA",
            pk.to_ascii_uppercase()
        ));
        assert!(get_cached_product_by_coord(&p_upper.coordinate).is_none());
        assert!(
            get_cached_product_by_coord(&p_lower.coordinate).is_some(),
            "distinct lowercase d-tag 'widgeta' must remain cached"
        );
        evict_deleted_product_coordinate(&p_lower.coordinate);
    }
}
