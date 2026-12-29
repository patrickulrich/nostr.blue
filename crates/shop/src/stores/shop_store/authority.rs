//! Live Checkout Authority Pre-Flight Verification (`authority.rs`).
//!
//! Runs before any payment is executed so buyers never pay stale prices,
//! deleted/expired listings, or merchants missing NIP-17 Kind-10050 DM inboxes:
//! 1. Re-fetches live `kind 30402` product revisions, `kind 5` deletions, and
//!    `kind 30406` merchant shipping options/policies.
//! 2. Verifies cryptographic signatures (`Event::verify()`), NIP-40 expiration
//!    (`is_expired_at(now)`), NIP-09 tombstones, `ListingStatus::is_purchasable()`,
//!    strict price integrity, and stock availability.
//! 3. Fetches Kind-`0` + Kind-`10050` (via `relay::nip65::fetch_events_from_indexers`
//!    because indexers are `DISCOVERY`-only!) plus payment config kinds (`10019`,
//!    `10022`, `10133`) for every merchant AND Kind-`10050` for the signed-in buyer.

use super::*;
use crate::utils::nip99::{CartItem, ListingStatus, Product, ShippingOption};
use nostrblue_protocol::nip99_commerce::{
    DeletionCandidate, ProductDeletionIndex,
};

/// Live payment & messaging capability summary for one merchant in a checkout.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MerchantCheckoutAuthority {
    pub merchant_pubkey: String,
    pub has_dm_inbox: bool,
    pub dm_inbox_relays: Vec<String>,
    pub lud16: Option<String>,
    pub has_cashu_mint: bool,
    pub has_bch_config: bool,
    pub has_scruple_config: bool,
    pub shipping_policy: Option<ShippingOption>,
    pub flat_shipping_options: Vec<ShippingOption>,
}

/// Specific pre-flight blocker or drift warning detected before checkout payment.
#[derive(Clone, Debug, PartialEq)]
pub enum ProductAuthorityIssue {
    Deleted {
        title: String,
        coordinate: String,
    },
    Expired {
        title: String,
        coordinate: String,
    },
    UnavailableStatus {
        title: String,
        status: ListingStatus,
    },
    PriceMalformed {
        title: String,
    },
    PriceChanged {
        title: String,
        old_display: String,
        new_display: String,
    },
    InsufficientStock {
        title: String,
        requested: u32,
        available: u32,
    },
    MissingBuyerInbox,
    MissingMerchantInbox {
        merchant_pubkey: String,
    },
    UnverifiedListing {
        title: String,
        coordinate: String,
        reason: String,
    },
    UnavailableAuthority {
        reason: String,
    },
}

impl ProductAuthorityIssue {
    /// True if this issue must block payment until resolved.
    /// Includes `PriceChanged` so buyers must explicitly accept refreshed live Kind-30402
    /// pricing before funding checkout.
    pub fn is_blocking(&self) -> bool {
        true
    }

    pub fn message(&self) -> String {
        match self {
            Self::Deleted { title, .. } => {
                format!("\"{title}\" was deleted by the merchant.")
            }
            Self::Expired { title, .. } => {
                format!("\"{title}\" has expired and is no longer available.")
            }
            Self::UnavailableStatus { title, status } => {
                format!(
                    "\"{title}\" is currently unavailable ({}).",
                    status.badge_label().unwrap_or("Unavailable")
                )
            }
            Self::PriceMalformed { title } => {
                format!("\"{title}\" has malformed or conflicting price metadata.")
            }
            Self::PriceChanged {
                title,
                old_display,
                new_display,
            } => {
                format!("\"{title}\" price updated from {old_display} to {new_display}.")
            }
            Self::InsufficientStock {
                title,
                requested,
                available,
            } => {
                format!("\"{title}\" has only {available} left in stock (requested {requested}).")
            }
            Self::MissingBuyerInbox => {
                "Your account has no NIP-17 DM inbox relays (kind 10050). Configure them in Settings → Relays so you can receive order receipts and tracking updates.".to_string()
            }
            Self::MissingMerchantInbox { merchant_pubkey } => {
                format!(
                    "Merchant {} has no NIP-17 DM inbox relays (kind 10050) and cannot receive private orders.",
                    crate::utils::format::format_npub_short(merchant_pubkey)
                )
            }
            Self::UnverifiedListing { title, reason, .. } => {
                format!("\"{title}\" could not be verified live on relays ({reason}).")
            }
            Self::UnavailableAuthority { reason } => reason.clone(),
        }
    }
}

/// Complete checkout pre-flight verification report.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CheckoutPreflightReport {
    pub ok: bool,
    pub refreshed_products: HashMap<String, Product>,
    pub merchant_authorities: HashMap<String, MerchantCheckoutAuthority>,
    pub buyer_has_dm_inbox: bool,
    pub issues: Vec<ProductAuthorityIssue>,
    pub verified_at: u64,
}

impl CheckoutPreflightReport {
    pub fn blocking_issues(&self) -> Vec<&ProductAuthorityIssue> {
        self.issues.iter().filter(|i| i.is_blocking()).collect()
    }

    pub fn warnings(&self) -> Vec<&ProductAuthorityIssue> {
        self.issues.iter().filter(|i| !i.is_blocking()).collect()
    }
}

/// Explicitly verify an embedded signed Nostr event JSON snapshot (e.g. from
/// an order `["evidence", id, json]` tag) before trusting historical quotes or
/// Event Market grants.
#[allow(dead_code)]
pub fn verify_embedded_evidence_event(raw_json: &str) -> Result<NostrEvent> {
    let ev = NostrEvent::from_json(raw_json)
        .map_err(|e| format!("Invalid embedded evidence JSON: {e}"))?;
    ev.verify()
        .map_err(|e| format!("Embedded evidence signature verification failed: {e}"))?;
    Ok(ev)
}

/// Run live pre-flight checkout authority verification across all items and
/// merchants in `items`.
pub async fn run_checkout_authority_preflight(
    items: &[CartItem],
) -> Result<CheckoutPreflightReport> {
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let now = now_secs();
    let now_ts = Timestamp::from(now);

    let mut merchant_pks: Vec<PublicKey> = Vec::new();
    let mut merchant_hex_set: HashSet<String> = HashSet::new();
    let mut prod_filters: Vec<Filter> = Vec::new();

    for item in items {
        let pk_lower = item.product.pubkey.trim().to_ascii_lowercase();
        if let Ok(pk) = PublicKey::from_hex(&pk_lower) {
            if merchant_hex_set.insert(pk_lower.clone()) {
                merchant_pks.push(pk);
            }
            prod_filters.push(
                Filter::new()
                    .kind(Kind::Custom(KIND_PRODUCT))
                    .author(pk)
                    .identifier(&item.product.d_tag)
                    .limit(1),
            );
        }
    }

    let buyer_pk = nostr_client::get_cached_pubkey().ok();
    let mut discovery_authors = merchant_pks.clone();
    if let Some(bpk) = buyer_pk
        && !discovery_authors.contains(&bpk)
    {
        discovery_authors.push(bpk);
    }

    // 1. Build parallel filters: live products, deletions, shipping options (including third-party
    //    referenced `30406:` coords per market-spec), and indexer discovery.
    let mut shipping_authors: Vec<PublicKey> = merchant_pks.clone();
    let mut shipping_author_hex: HashSet<String> = merchant_hex_set.clone();
    let mut third_party_shipping_filters: Vec<Filter> = Vec::new();
    let mut seen_tp_coords: HashSet<String> = HashSet::new();
    for item in items {
        for raw_coord in &item.product.shipping_options {
            let norm = normalize_shop_coord(raw_coord);
            let parts: Vec<&str> = norm.splitn(3, ':').collect();
            if parts.len() == 3
                && parts[0] == "30406"
                && let Ok(ship_pk) = PublicKey::from_hex(parts[1])
                && !merchant_hex_set.contains(parts[1])
                && seen_tp_coords.insert(norm.clone())
            {
                if shipping_author_hex.insert(parts[1].to_string()) {
                    shipping_authors.push(ship_pk);
                }
                third_party_shipping_filters.push(
                    Filter::new()
                        .kind(Kind::Custom(KIND_SHIPPING))
                        .author(ship_pk)
                        .identifier(parts[2])
                        .limit(1),
                );
            }
        }
    }

    let del_filter = Filter::new()
        .kind(Kind::EventDeletion)
        .authors(shipping_authors)
        .custom_tags(
            SingleLetterTag::from_char('k').unwrap(),
            [KIND_PRODUCT.to_string(), KIND_SHIPPING.to_string()],
        )
        .limit(200);
    let mut shipping_filters = vec![
        Filter::new()
            .kind(Kind::Custom(KIND_SHIPPING))
            .authors(merchant_pks.clone())
            .limit(100),
    ];
    shipping_filters.extend(third_party_shipping_filters);
    let indexer_filter = Filter::new()
        .kinds([
            Kind::Metadata,
            Kind::InboxRelays,
            Kind::Custom(10019),
            Kind::Custom(10022),
            Kind::Custom(10133),
        ])
        .authors(discovery_authors)
        .limit(200);

    let marketplace_urls =
        crate::stores::relay::specialty::ensure_marketplace_relays_connected(&client).await;
    let commerce_prod_targets: Vec<_> = marketplace_urls
        .iter()
        .filter_map(|u| nostr::types::url::RelayUrl::parse(u.as_str()).ok())
        .map(|u| (u, prod_filters.clone()))
        .collect();
    let has_commerce_prod_targets = !commerce_prod_targets.is_empty();
    let commerce_ship_targets: Vec<_> = marketplace_urls
        .iter()
        .filter_map(|u| nostr::types::url::RelayUrl::parse(u.as_str()).ok())
        .map(|u| (u, shipping_filters.clone()))
        .collect();

    let (pool_prods, commerce_prods, del_res, ship_res, commerce_ship_res, discovery_res) = futures::join!(
        nostr_client::fetch_with_client(
            &client,
            nostr_client::FetchTarget::Auto(prod_filters),
            nostr_client::FetchProfile::Ui,
        ),
        async {
            if commerce_prod_targets.is_empty() {
                Ok(Vec::new())
            } else {
                nostr_client::fetch_with_client(
                    &client,
                    nostr_client::FetchTarget::Targeted(commerce_prod_targets),
                    nostr_client::FetchProfile::Discovery,
                )
                .await
            }
        },
        nostr_client::fetch_with_client(
            &client,
            nostr_client::FetchTarget::Auto(vec![del_filter]),
            nostr_client::FetchProfile::Ui,
        ),
        nostr_client::fetch_with_client(
            &client,
            nostr_client::FetchTarget::Auto(shipping_filters),
            nostr_client::FetchProfile::Ui,
        ),
        async {
            if commerce_ship_targets.is_empty() {
                Ok(Vec::new())
            } else {
                nostr_client::fetch_with_client(
                    &client,
                    nostr_client::FetchTarget::Targeted(commerce_ship_targets),
                    nostr_client::FetchProfile::Discovery,
                )
                .await
            }
        },
        crate::stores::relay::nip65::fetch_events_from_indexers(
            &client,
            indexer_filter,
            Duration::from_secs(6),
        ),
    );

    let mut transport_issues: Vec<ProductAuthorityIssue> = Vec::new();
    let del_events: Vec<NostrEvent> = match del_res {
        Ok(evs) => evs,
        Err(e) => {
            log::warn!("Checkout authority deletion fetch failed: {e}");
            transport_issues.push(ProductAuthorityIssue::UnavailableAuthority {
                reason: "Could not verify merchant deletion status from relays. Retry before paying.".to_string(),
            });
            Vec::new()
        }
    };
    crate::stores::event_cache::warm_events_from_db(&del_events);
    let deletion_index = ProductDeletionIndex::from_events(&del_events);

    let pool_prods_failed = pool_prods.is_err();
    let commerce_prods_failed = has_commerce_prod_targets && commerce_prods.is_err();
    if pool_prods_failed && (!has_commerce_prod_targets || commerce_prods_failed) {
        transport_issues.push(ProductAuthorityIssue::UnavailableAuthority {
            reason: "Could not fetch live product listings from relays. Check your connection and retry.".to_string(),
        });
    }

    // 3. Collect newest verified product revision per exact-case-d-tag normalized coordinate
    let mut newest_event_by_coord: HashMap<String, NostrEvent> = HashMap::new();
    for batch in [pool_prods.unwrap_or_default(), commerce_prods.unwrap_or_default()] {
        for ev in batch {
            if ev.verify().is_err() {
                continue;
            }
            if let Ok(parsed) = parse_product(&ev) {
                let key = normalize_shop_coord(&parsed.coordinate);
                newest_event_by_coord
                    .entry(key)
                    .and_modify(|prev| {
                        if ev.created_at > prev.created_at {
                            *prev = ev.clone();
                        }
                    })
                    .or_insert(ev);
            }
        }
    }

    // 4. Parse merchant & third-party shipping policies & flat options
    let mut shipping_by_merchant: HashMap<String, HashMap<String, ShippingOption>> = HashMap::new();
    let mut all_live_shipping_by_coord: HashMap<String, ShippingOption> = HashMap::new();
    for batch in [ship_res.unwrap_or_default(), commerce_ship_res.unwrap_or_default()] {
        for ev in batch {
            if nostrblue_protocol::event::is_event_expired_at(&ev, now_ts.as_secs())
                || ev.verify().is_err()
            {
                continue;
            }
            if let Ok(opt) = parse_shipping(&ev) {
                let coord_key = normalize_shop_coord(&opt.coordinate);
                let deleted = deletion_index.is_deleted(&DeletionCandidate {
                    event_id: opt.event_id.clone(),
                    author_pubkey: opt.pubkey.clone(),
                    coordinate: Some(coord_key.clone()),
                    created_at: opt.created_at,
                });
                if deleted {
                    continue;
                }
                cache_shipping(opt.clone());
                all_live_shipping_by_coord
                    .entry(coord_key)
                    .and_modify(|prev| {
                        if opt.created_at > prev.created_at {
                            *prev = opt.clone();
                        }
                    })
                    .or_insert_with(|| opt.clone());
                shipping_by_merchant
                    .entry(opt.pubkey.to_ascii_lowercase())
                    .or_default()
                    .entry(opt.d_tag.clone())
                    .and_modify(|prev| {
                        if opt.created_at > prev.created_at {
                            *prev = opt.clone();
                        }
                    })
                    .or_insert(opt);
            }
        }
    }

    // 5. Resolve discovery capabilities (kind 0, 10050, 10019, 10022, 10133)
    let mut merchant_authorities: HashMap<String, MerchantCheckoutAuthority> = HashMap::new();
    for pk_hex in &merchant_hex_set {
        let mut auth = MerchantCheckoutAuthority {
            merchant_pubkey: pk_hex.clone(),
            ..Default::default()
        };
        if let Some(profile) = crate::stores::profiles::get_cached_profile(pk_hex) {
            auth.lud16 = profile.lud16.filter(|s| !s.trim().is_empty());
        }
        if let Some(opts) = shipping_by_merchant.remove(pk_hex) {
            for opt in opts.into_values() {
                if opt.is_policy_table() {
                    if auth
                        .shipping_policy
                        .as_ref()
                        .is_none_or(|prev| opt.created_at > prev.created_at)
                    {
                        auth.shipping_policy = Some(opt);
                    }
                } else {
                    auth.flat_shipping_options.push(opt);
                }
            }
        }
        // Also attach any verified third-party Kind-30406 flat options referenced by this merchant's items.
        for item in items.iter().filter(|i| i.product.pubkey.eq_ignore_ascii_case(pk_hex)) {
            for raw_coord in &item.product.shipping_options {
                let norm = normalize_shop_coord(raw_coord);
                if let Some(opt) = all_live_shipping_by_coord.get(&norm)
                    && !opt.is_policy_table()
                    && !auth
                        .flat_shipping_options
                        .iter()
                        .any(|existing| normalize_shop_coord(&existing.coordinate) == norm)
                {
                    auth.flat_shipping_options.push(opt.clone());
                }
            }
        }
        merchant_authorities.insert(pk_hex.clone(), auth);
    }

    let mut buyer_has_dm_inbox = false;
    if let Ok(disc_events) = discovery_res {
        for ev in disc_events {
            let author_hex = ev.pubkey.to_hex().to_ascii_lowercase();
            match ev.kind {
                Kind::InboxRelays => {
                    let relays: Vec<String> = ev
                        .tags
                        .iter()
                        .filter(|t| t.kind() == "relay")
                        .filter_map(|t| t.content().map(str::to_string))
                        .collect();
                    if !relays.is_empty() {
                        if buyer_pk.is_some_and(|b| b.to_hex().eq_ignore_ascii_case(&author_hex)) {
                            buyer_has_dm_inbox = true;
                        }
                        if let Some(auth) = merchant_authorities.get_mut(&author_hex) {
                            auth.has_dm_inbox = true;
                            auth.dm_inbox_relays = relays;
                        }
                    }
                }
                Kind::Metadata | Kind::Custom(10019) | Kind::Custom(10022) | Kind::Custom(10133) => {
                    if let Some(auth) = merchant_authorities.get_mut(&author_hex) {
                        apply_merchant_discovery_event(auth, &ev);
                    }
                }
                _ => {}
            }
        }
    }

    // Fallback to DM store inbox resolver for buyer and any merchant still missing from indexer batch
    if !buyer_has_dm_inbox && let Some(bpk) = buyer_pk {
        let urls = crate::stores::dms::inbox_relay_urls_for(bpk).await;
        buyer_has_dm_inbox = !urls.is_empty();
    }
    for (pk_hex, auth) in &mut merchant_authorities {
        if !auth.has_dm_inbox
            && let Ok(pk) = PublicKey::from_hex(pk_hex)
        {
            let urls = crate::stores::dms::inbox_relay_urls_for(pk).await;
            if !urls.is_empty() {
                auth.has_dm_inbox = true;
                auth.dm_inbox_relays = urls;
            }
        }
    }

    // 6. Evaluate every cart item against live revisions, tombstones, expiration, and stock
    let mut issues: Vec<ProductAuthorityIssue> = transport_issues;
    let mut refreshed_products: HashMap<String, Product> = HashMap::new();

    if buyer_pk.is_some() && !buyer_has_dm_inbox {
        issues.push(ProductAuthorityIssue::MissingBuyerInbox);
    }
    for (pk_hex, auth) in &merchant_authorities {
        if !auth.has_dm_inbox {
            issues.push(ProductAuthorityIssue::MissingMerchantInbox {
                merchant_pubkey: pk_hex.clone(),
            });
        }
    }

    for item in items {
        let coord_key = normalize_shop_coord(&item.product.coordinate);
        let live_ev = newest_event_by_coord.get(&coord_key);

        // Check tombstones against the cached snapshot first so a deleted listing that relays
        // already purged surfaces clearly as Deleted rather than generic UnverifiedListing.
        let cached_deleted = deletion_index.is_deleted(&DeletionCandidate {
            event_id: item.product.event_id.clone(),
            author_pubkey: item.product.pubkey.clone(),
            coordinate: Some(coord_key.clone()),
            created_at: item.product.created_at,
        }) || crate::stores::shop_store::feeds::is_product_deleted_in_cache(&item.product);
        if cached_deleted && live_ev.is_none() {
            issues.push(ProductAuthorityIssue::Deleted {
                title: item.product.title.clone(),
                coordinate: item.product.coordinate.clone(),
            });
            continue;
        }

        let Some(ev) = live_ev else {
            issues.push(ProductAuthorityIssue::UnverifiedListing {
                title: item.product.title.clone(),
                coordinate: item.product.coordinate.clone(),
                reason: "live listing event not found on connected relays".to_string(),
            });
            continue;
        };

        let is_expired = nostrblue_protocol::event::is_event_expired_at(ev, now_ts.as_secs());
        let live_product = match parse_product(ev) {
            Ok(p) => {
                cache_product(p.clone());
                p
            }
            Err(e) => {
                issues.push(ProductAuthorityIssue::UnverifiedListing {
                    title: item.product.title.clone(),
                    coordinate: item.product.coordinate.clone(),
                    reason: format!("live listing failed validation: {e}"),
                });
                continue;
            }
        };

        let is_deleted = deletion_index.is_deleted(&DeletionCandidate {
            event_id: live_product.event_id.clone(),
            author_pubkey: live_product.pubkey.clone(),
            coordinate: Some(coord_key.clone()),
            created_at: live_product.created_at,
        }) || crate::stores::shop_store::feeds::is_product_deleted_in_cache(&live_product);

        if is_deleted {
            issues.push(ProductAuthorityIssue::Deleted {
                title: live_product.title.clone(),
                coordinate: live_product.coordinate.clone(),
            });
            continue;
        }
        if is_expired {
            issues.push(ProductAuthorityIssue::Expired {
                title: live_product.title.clone(),
                coordinate: live_product.coordinate.clone(),
            });
            continue;
        }
        if live_product.price_evidence_malformed {
            issues.push(ProductAuthorityIssue::PriceMalformed {
                title: live_product.title.clone(),
            });
        }
        let status = live_product.listing_status();
        if !status.is_purchasable() {
            issues.push(ProductAuthorityIssue::UnavailableStatus {
                title: live_product.title.clone(),
                status,
            });
        }
        if let Some(avail) = live_product.stock
            && live_product.product_type != ProductType::Variable
            && item.quantity > avail
        {
            issues.push(ProductAuthorityIssue::InsufficientStock {
                title: live_product.title.clone(),
                requested: item.quantity,
                available: avail,
            });
        }
        if (live_product.price.amount - item.product.price.amount).abs() > 1e-9
            || !live_product
                .price
                .currency
                .eq_ignore_ascii_case(&item.product.price.currency)
        {
            issues.push(ProductAuthorityIssue::PriceChanged {
                title: live_product.title.clone(),
                old_display: item.product.price.display_compact(),
                new_display: live_product.price.display_compact(),
            });
        }

        refreshed_products.insert(coord_key, live_product);
    }

    let ok = !issues.iter().any(ProductAuthorityIssue::is_blocking);
    Ok(CheckoutPreflightReport {
        ok,
        refreshed_products,
        merchant_authorities,
        buyer_has_dm_inbox,
        issues,
        verified_at: now,
    })
}

fn apply_merchant_discovery_event(
    auth: &mut MerchantCheckoutAuthority,
    ev: &nostr::event::Event,
) {
    match ev.kind {
        Kind::Metadata => {
            if let Ok(meta) = serde_json::from_str::<serde_json::Value>(&ev.content)
                && let Some(lud16) = meta
                    .get("lud16")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                auth.lud16 = Some(lud16.to_string());
            }
        }
        Kind::Custom(10019) => {
            auth.has_cashu_mint = true;
        }
        Kind::Custom(10022) => {
            // Kind 10022 is Scruple Tip Configuration (`scruple_tips.rs`).
            auth.has_scruple_config = true;
        }
        Kind::Custom(10133) => {
            // Kind 10133 is NIP-A3 Payment Targets (`nipa3.rs`), which carries
            // `bitcoincash` (BCH), `scruple`, `lightning`, `spark`, etc.
            let targets = crate::utils::nips::nipa3::parse_payto_targets(ev);
            if targets.iter().any(|t| {
                t.payto_type == "bitcoincash"
                    && nostrblue_protocol::nips::bch_tips::is_valid_cashaddr(&t.address)
            }) {
                auth.has_bch_config = true;
            }
            if targets.iter().any(|t| t.payto_type == "scruple") {
                auth.has_scruple_config = true;
            }
            if auth.lud16.is_none()
                && let Some(ln) = targets
                    .iter()
                    .find(|t| t.payto_type == "lightning" && !t.address.is_empty())
            {
                auth.lud16 = Some(ln.address.clone());
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent, Tag};
    use nostr::key::Keys;

    #[test]
    fn discovery_maps_10022_to_scruple_and_10133_bitcoincash_to_bch() {
        let keys = Keys::generate();
        let mut auth = MerchantCheckoutAuthority {
            merchant_pubkey: keys.public_key().to_hex(),
            ..Default::default()
        };

        let ev_10022 = EventBuilder::new(Kind::Custom(10022), "")
            .finalize(&keys)
            .unwrap();
        apply_merchant_discovery_event(&mut auth, &ev_10022);
        assert!(auth.has_scruple_config);
        assert!(!auth.has_bch_config);

        let mut auth_bch = MerchantCheckoutAuthority {
            merchant_pubkey: keys.public_key().to_hex(),
            ..Default::default()
        };
        let ev_10133 = EventBuilder::new(Kind::Custom(10133), "")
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
        apply_merchant_discovery_event(&mut auth_bch, &ev_10133);
        assert!(auth_bch.has_bch_config);
        assert!(!auth_bch.has_scruple_config);
    }
}
