use super::super::nip51_lists;
use super::*;
use crate::stores::nostr_client;
use dioxus::signals::ReadableExt;
use nostr_sdk::prelude::{
    Client, Filter, FromBech32, Kind, PublicKey, RelayCapabilities, RelayUrl,
    SubscriptionId,
};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

/// Map a NIP-65 `RelayConfig` to exact SDK `RelayCapabilities`.
pub fn capabilities_for_relay_config(cfg: &RelayConfig) -> RelayCapabilities {
    let mut caps = RelayCapabilities::NONE;
    if cfg.read {
        caps |= RelayCapabilities::READ;
    }
    if cfg.write {
        caps |= RelayCapabilities::WRITE;
    }
    caps
}

/// Add or update a NIP-65 relay in the pool with exact `READ`/`WRITE` capabilities.
///
/// Because `client.add_relay` only ORs capabilities on existing relays, this also
/// clears stale `READ` or `WRITE` bits when a relay switches to read-only or
/// write-only, preventing public broadcasts from leaking to read-only relays.
pub async fn apply_relay_with_capabilities(
    client: &Client,
    url: RelayUrl,
    caps: RelayCapabilities,
) -> Result<bool, nostr_sdk::error::Error> {
    if caps == RelayCapabilities::NONE {
        return Ok(false);
    }
    let added = client.add_relay(url.clone()).capabilities(caps).await?;
    if let Ok(Some(relay)) = client.relay(&url).await {
        let rc = relay.capabilities();
        if caps.has_any(RelayCapabilities::READ) {
            rc.add(RelayCapabilities::READ);
        } else {
            rc.remove(RelayCapabilities::READ);
        }
        if caps.has_any(RelayCapabilities::WRITE) {
            rc.add(RelayCapabilities::WRITE);
        } else {
            rc.remove(RelayCapabilities::WRITE);
        }
    }
    Ok(added)
}

/// Add a NIP-17 DM inbox relay (kind 10050) as `GOSSIP`-only so public
/// broadcast writes and untargeted REQs never touch dedicated DM relays.
pub async fn add_dm_relay_isolated(
    client: &Client,
    url: RelayUrl,
) -> Result<bool, nostr_sdk::error::Error> {
    client
        .add_relay(url)
        .capabilities(RelayCapabilities::GOSSIP)
        .await
}

/// Initialize relay lists for a read-only `npub` session (no signer attached).
pub async fn init_read_only_relay_lists(
    user_pubkey: PublicKey,
    client: Arc<Client>,
) -> Result<(), String> {
    init_relay_lists_for_pubkey(user_pubkey, client).await
}

/// Initialize relay lists for current user on startup
/// This is called once when the client starts up with a signer.
///
/// This fetches the user's own relay lists (kind 10002/10050) for Settings UI display.
/// The SDK's gossip feature handles staleness and routing automatically - this is just
/// for showing the user their current published relay configuration.
///
/// # Arguments
/// * `client` - The Nostr client instance
pub async fn init_user_relay_lists(client: Arc<Client>) -> Result<(), String> {
    let user_pubkey = nostr_client::get_cached_pubkey().map_err(|_| "No signer attached")?;
    init_relay_lists_for_pubkey(user_pubkey, client).await
}

/// Apply a parsed `RelayListMetadata` (general NIP-65 relays + DM inbox relays)
/// to `client`, pruning bootstrap `DEFAULT_RELAYS` that are not part of the
/// user's own list (except non-default specialty/Mostro relays).
pub(super) async fn apply_metadata_relays_to_pool(client: &Client, metadata: &RelayListMetadata) {
    let blocked = BLOCKED_RELAYS.peek().clone();
    for relay_config in &metadata.relays {
        let normalized = relay_config.url.trim_end_matches('/');
        if blocked
            .iter()
            .any(|b| b.trim_end_matches('/') == normalized)
        {
            log::info!("Skipping blocked NIP-65 relay: {}", relay_config.url);
            continue;
        }
        if !super::super::coverage::is_connectable_relay_url(&relay_config.url) {
            log::warn!(
                "Skipping unconnectable NIP-65 relay (own relay list, nip65 apply): {}",
                relay_config.url
            );
            continue;
        }
        if let Ok(url) = RelayUrl::parse(&relay_config.url) {
            let caps = capabilities_for_relay_config(relay_config);
            match apply_relay_with_capabilities(client, url, caps).await {
                Ok(added) => {
                    log::info!(
                        "NIP-65 relay {} (new={}, read={}, write={})",
                        relay_config.url,
                        added,
                        relay_config.read,
                        relay_config.write
                    )
                }
                Err(e) => {
                    log::debug!("NIP-65 relay {} skipped: {}", relay_config.url, e)
                }
            }
        }
    }
    // Demote / prune bootstrap DEFAULT_RELAYS that are not part of the
    // user's NIP-65 list so public writes and reads honor the user's
    // kind-10002 declaration instead of leaking to hardcoded defaults.
    if !metadata.relays.is_empty() {
        let user_urls: std::collections::HashSet<String> = metadata
            .relays
            .iter()
            .map(|r| r.url.trim_end_matches('/').to_string())
            .collect();
        let dm_urls: std::collections::HashSet<String> = metadata
            .dm_relays
            .iter()
            .map(|u| u.trim_end_matches('/').to_string())
            .collect();
        for default_url in super::super::DEFAULT_RELAYS {
            let norm = default_url.trim_end_matches('/');
            if user_urls.contains(norm) {
                continue;
            }
            if let Ok(parsed) = RelayUrl::parse(default_url) {
                if dm_urls.contains(norm) {
                    if let Ok(Some(relay)) = client.relay(&parsed).await {
                        relay.capabilities().remove(RelayCapabilities::READ);
                        relay.capabilities().remove(RelayCapabilities::WRITE);
                        relay.capabilities().add(RelayCapabilities::GOSSIP);
                    }
                } else if !is_non_default_persistent_relay(&parsed) {
                    log::info!(
                        "Pruning unused default relay not in user NIP-65 list: {}",
                        default_url
                    );
                    let _ = client.remove_relay(parsed).force().await;
                }
            }
        }
    }
    for dm_relay in &metadata.dm_relays {
        let normalized = dm_relay.trim_end_matches('/');
        if blocked
            .iter()
            .any(|b| b.trim_end_matches('/') == normalized)
        {
            log::info!("Skipping blocked DM relay: {}", dm_relay);
            continue;
        }
        if !super::super::coverage::is_connectable_relay_url(dm_relay) {
            log::warn!(
                "Skipping unconnectable DM relay (own relay list, nip65 apply): {}",
                dm_relay
            );
            continue;
        }
        if let Ok(url) = RelayUrl::parse(dm_relay) {
            match add_dm_relay_isolated(client, url).await {
                Ok(added) => log::info!("DM relay {} (new={}, isolated=GOSSIP)", dm_relay, added),
                Err(e) => log::debug!("DM relay {} skipped: {}", dm_relay, e),
            }
        }
    }
}

/// Re-apply cached NIP-65, DM, local, and indexer relays onto a freshly rebuilt
/// client (e.g. after a native SOCKS5/Tor proxy change) and restart the live
/// relay-list subscription on the new client.
pub async fn reapply_cached_relays_to_client(client: Arc<Client>) {
    crate::services::admission_policy::refresh_relay_mirrors();
    let cached_metadata = USER_RELAY_METADATA.peek().clone();
    if let Some(metadata) = cached_metadata {
        apply_metadata_relays_to_pool(&client, &metadata).await;
    }
    apply_local_relays_to_client(client.clone()).await;
    reconcile_indexer_pool(client.clone()).await;
    client.connect().await;
    if crate::stores::auth_store::is_authenticated() {
        stop_relay_list_subscription().await;
        start_relay_list_subscription().await;
    }
}

/// Merge a freshly fetched `RelayListMetadata` with previously seeded/applied
/// metadata field-by-field so a partial network fetch (e.g. kind 10002 found
/// while kind 10050 timed out, or stale relay response older than disk mirror)
/// never wipes out valid disk-seeded general or DM relays.
fn merge_relay_list_metadata(
    fetched: RelayListMetadata,
    existing: Option<&RelayListMetadata>,
) -> RelayListMetadata {
    let Some(prev) = existing else {
        return fetched;
    };
    let (relays, updated_at) =
        if fetched.updated_at > 0 && fetched.updated_at >= prev.updated_at {
            (fetched.relays, fetched.updated_at)
        } else if prev.updated_at > 0 {
            (prev.relays.clone(), prev.updated_at)
        } else if !fetched.relays.is_empty() {
            (fetched.relays, fetched.updated_at)
        } else {
            (prev.relays.clone(), prev.updated_at)
        };
    let (dm_relays, dm_relays_updated_at) = if fetched.dm_relays_updated_at > 0
        && fetched.dm_relays_updated_at >= prev.dm_relays_updated_at
    {
        (fetched.dm_relays, fetched.dm_relays_updated_at)
    } else if prev.dm_relays_updated_at > 0 {
        (prev.dm_relays.clone(), prev.dm_relays_updated_at)
    } else if !fetched.dm_relays.is_empty() {
        (fetched.dm_relays, fetched.dm_relays_updated_at)
    } else {
        (prev.dm_relays.clone(), prev.dm_relays_updated_at)
    };
    RelayListMetadata {
        relays,
        dm_relays,
        updated_at,
        dm_relays_updated_at,
    }
}

pub(super) async fn init_relay_lists_for_pubkey(
    user_pubkey: PublicKey,
    client: Arc<Client>,
) -> Result<(), String> {
    let session_gen = crate::stores::auth_store::session_generation();
    log::info!(
        "Loading relay lists for Settings UI for {}",
        user_pubkey.to_hex()
    );
    let existing = USER_RELAY_METADATA.peek().clone();
    match fetch_relay_list(user_pubkey, client.clone()).await {
        Ok(fetched) => {
            if !crate::stores::auth_store::session_current(session_gen) {
                log::debug!("init_relay_lists_for_pubkey: session changed during fetch, aborting");
                return Ok(());
            }
            // Archive inbound signed kind 10002 / 10050 events into BackupConflictGuard
            // from the SDK database that `fetch_relay_list` just populated.
            let backup_filter = Filter::new()
                .author(user_pubkey)
                .kinds([Kind::RelayList, Kind::InboxRelays])
                .limit(10);
            if let Ok(db_events) = client.database().query(backup_filter).await {
                if let Some(ev_10002) = db_events
                    .iter()
                    .filter(|e| e.kind == Kind::RelayList)
                    .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)))
                {
                    crate::stores::list_backup_guard::observe_inbound_event(ev_10002, None);
                }
                if let Some(ev_10050) = db_events
                    .iter()
                    .filter(|e| e.kind == Kind::InboxRelays)
                    .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)))
                {
                    crate::stores::list_backup_guard::observe_inbound_event(ev_10050, None);
                }
            }
            let metadata = merge_relay_list_metadata(fetched, existing.as_ref());
            log::info!(
                "Loaded {} general relays and {} DM relays",
                metadata.relays.len(),
                metadata.dm_relays.len()
            );
            // Update the signal and AUTH mirror BEFORE adding/connecting the
            // newly discovered user relays so early NIP-42 AUTH challenges on
            // newly added relays immediately see Tier 1 approval.
            {
                let _span = crate::platform::perf::begin("sigwrite:USER_RELAY_METADATA_apply");
                *USER_RELAY_METADATA.write() = Some(metadata.clone());
            }
            crate::services::admission_policy::refresh_relay_mirrors();
            apply_metadata_relays_to_pool(&client, &metadata).await;
            if !crate::stores::auth_store::session_current(session_gen) {
                return Ok(());
            }
            crate::services::search_relays::invalidate_search_relay_cache().await;
            log::debug!("Invalidated search relay cache after NIP-65 update");
            Ok(())
        }
        Err(e) => {
            if !crate::stores::auth_store::session_current(session_gen) {
                log::debug!("init_relay_lists_for_pubkey: session changed during error fallback, aborting");
                return Ok(());
            }
            let has_real_existing = existing
                .as_ref()
                .is_some_and(|m| m.updated_at > 0 || m.dm_relays_updated_at > 0);
            if has_real_existing {
                log::warn!(
                    "Relay list network refresh failed ({e}); preserving seeded USER_RELAY_METADATA"
                );
                crate::services::admission_policy::refresh_relay_mirrors();
                return Err(e);
            }

            log::warn!("No relay lists found: {}, using defaults", e);

            let blocked = BLOCKED_RELAYS.peek().clone();
            for dm_relay_url in default_dm_relays() {
                if !crate::stores::auth_store::session_current(session_gen) {
                    return Ok(());
                }
                let normalized = dm_relay_url.trim_end_matches('/');
                if blocked
                    .iter()
                    .any(|b| b.trim_end_matches('/') == normalized)
                {
                    continue;
                }
                if !super::super::coverage::is_connectable_relay_url(&dm_relay_url) {
                    log::warn!(
                        "Skipping unconnectable DM relay (default fallback, nip65 apply): {}",
                        dm_relay_url
                    );
                    continue;
                }
                if let Ok(url) = RelayUrl::parse(&dm_relay_url) {
                    let _ = add_dm_relay_isolated(&client, url).await;
                }
            }

            if !crate::stores::auth_store::session_current(session_gen) {
                return Ok(());
            }
            let default = RelayListMetadata {
                relays: default_relays(),
                dm_relays: default_dm_relays(),
                updated_at: 0,
                dm_relays_updated_at: 0,
            };
            // v3 tripwire (see the Ok arm above).
            {
                let _span = crate::platform::perf::begin("sigwrite:USER_RELAY_METADATA_default");
                *USER_RELAY_METADATA.write() = Some(default);
            }
            crate::services::admission_policy::refresh_relay_mirrors();
            crate::services::search_relays::invalidate_search_relay_cache().await;
            log::debug!("Invalidated search relay cache after NIP-65 fallback");
            log::info!(
                "Using default relays. User can configure and publish their relay lists."
            );
            Err(e)
        }
    }
}

/// Version guard for the unified own-lists loader: the `created_at` of the
/// newest list event applied per kind this session. Prevents a stale copy
/// (e.g. an indexer backup lagging the user's own relays) from regressing a
/// fresher signal write.
static OWN_LIST_APPLIED_AT: std::sync::LazyLock<std::sync::Mutex<HashMap<u16, u64>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

/// Forget the per-kind "newest applied" timestamps. Account-scoped: after an
/// account switch the guard must not compare the next account's lists
/// against the previous account's (an older list would be skipped as
/// stale). Called from the central logout registry.
pub fn reset_own_list_guard() {
    OWN_LIST_APPLIED_AT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

/// Write an own-list value with partial-read safety: authoritative
/// (complete) reads always win — including a legitimate empty clear; partial
/// reads (decrypt failed, e.g. an extension without NIP-44 support) only
/// seed an empty signal and never clobber disk-seeded state. Returns `true`
/// when the signal was written.
pub(super) fn write_own_list(
    signal: &GlobalSignal<Vec<String>>,
    urls: Vec<String>,
    complete: bool,
) -> bool {
    if complete || (signal.peek().is_empty() && !urls.is_empty()) {
        *signal.write() = urls;
        true
    } else {
        false
    }
}

/// Apply a batch of the user's own NIP-51 relay-list events to the global
/// signals.
///
/// Collect phase (awaits): newest-wins fold per kind, then decrypt+merge each
/// winner through the shared codec. Write phase: a synchronous burst of
/// signal writes — a `GlobalSignal::write()` guard must never be held across
/// a yield point (Dioxus `BorrowMutError`).
pub(super) async fn apply_own_nip51_lists(events: Vec<nostr::event::Event>) {
    let session_gen = crate::stores::auth_store::session_generation();
    let newest = nip51_lists::fold_newest_per_kind(events);
    let mut to_apply: Vec<(u16, u64, nip51_lists::MergedRelayList)> = Vec::new();
    for (kind, event) in newest {
        if !crate::stores::auth_store::session_current(session_gen) {
            return;
        }
        if !nip51_lists::OWN_RELAY_LIST_KINDS.iter().any(|k| k.as_u16() == kind) {
            continue;
        }
        let created_at = event.created_at.as_secs();
        let applied_at = OWN_LIST_APPLIED_AT
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&kind)
            .copied()
            .unwrap_or(0);
        if created_at < applied_at {
            log::debug!(
                "Skipping stale own relay list kind {kind} ({created_at} < {applied_at})"
            );
            continue;
        }
        let merged = nip51_lists::merge_relay_list_event(&event).await;
        if !crate::stores::auth_store::session_current(session_gen) {
            return;
        }
        to_apply.push((kind, created_at, merged));
    }
    if !crate::stores::auth_store::session_current(session_gen) {
        return;
    }

    for (kind, created_at, merged) in to_apply {
        let urls = merged.urls().to_vec();
        let complete = merged.is_complete();
        let written = match kind {
            10086 => write_own_list(&INDEXER_RELAYS, urls, complete),
            10087 => write_own_list(&PROXY_RELAYS, urls, complete),
            10089 => write_own_list(&TRUSTED_RELAYS, urls, complete),
            10006 => write_own_list(&BLOCKED_RELAYS, urls, complete),
            10013 => write_own_list(&OUTBOX_RELAYS, urls, complete),
            // Search/favorites: an authoritative empty clear falls back to
            // the defaults below (the app cannot search/browse with zero
            // relays — "never empty" accessor semantics).
            10007 => {
                let has_explicit = !urls.is_empty();
                let written = write_own_list(&SEARCH_RELAYS, urls, complete);
                if SEARCH_RELAYS.peek().is_empty() {
                    *SEARCH_RELAYS.write() = default_search_relays();
                    set_search_relays_user_configured(false);
                } else if written && has_explicit {
                    set_search_relays_user_configured(true);
                }
                written
            }
            10012 => {
                let has_explicit = !urls.is_empty();
                let written = write_own_list(&FAVORITE_RELAYS, urls, complete);
                if FAVORITE_RELAYS.peek().is_empty() {
                    set_favorite_relays_user_configured(false);
                    *FAVORITE_RELAYS.write() = default_favorite_relays();
                } else if written && has_explicit {
                    set_favorite_relays_user_configured(true);
                }
                written
            }
            // Broadcast: the signal is the union of the local (browser)
            // list and the Nostr kind 10088 list. Only the Nostr portion is
            // mirrored per-pubkey so local-only entries never leak into it.
            10088
                if (complete || (BROADCAST_RELAYS.peek().is_empty() && !urls.is_empty())) =>
            {
                let union =
                    nip51_lists::merge_urls(BROADCAST_RELAYS.peek().clone(), urls.clone());
                *BROADCAST_RELAYS.write() = union;
                if let Ok(pk) = nostr_client::get_cached_pubkey() {
                    super::super::persistence::persist_list_mirror(&pk, "broadcast", &urls);
                }
                true
            }
            _ => false,
        };
        if written {
            OWN_LIST_APPLIED_AT
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(kind, created_at);
        }
    }

    // Defaults-if-unseeded for kinds that ship defaults and produced no
    // event this pass (a disk-seeded custom list must survive an empty or
    // failed network fetch — see `apply_defaults_if_unseeded`).
    apply_defaults_if_unseeded(Ok(Vec::new()), &SEARCH_RELAYS, default_search_relays, "search");
    apply_defaults_if_unseeded(
        Ok(Vec::new()),
        &FAVORITE_RELAYS,
        default_favorite_relays,
        "favorite",
    );
}

/// Shared post-apply steps: persist the mirror, make the user's indexer list
/// authoritative in the pool, and re-enable profile fetches that were marked
/// exhausted while the (possibly wrong, default or dead) indexer set was in
/// use (issue #374).
pub(super) async fn finalize_own_lists_applied(client: Arc<Client>) {
    crate::services::admission_policy::refresh_relay_mirrors();
    super::super::persistence::persist_public_relay_lists();
    reconcile_indexer_pool(client).await;
    crate::stores::profiles::reset_profile_exhaustion();
}

/// Initialize all own NIP-51 relay lists for the current user.
///
/// One REQ for kinds 10006/10007/10012/10013/10086/10087/10088/10089 against
/// the user's relays (`client.fetch_events` targets READ-flagged members,
/// which include the user's full kind 10002 set once `USER_RELAYS_APPLIED`
/// is true). Each kind folds newest-wins, then merges the public `relay`
/// tags with the NIP-44-encrypted `.content` (legacy NIP-04 fallback per
/// NIP-51's compatibility clause). On fetch error the disk-seeded values are
/// kept untouched (the caller logs and moves on).
///
/// This replaces the old split `init_nip51_relay_lists` (public-tags-only
/// parse via four separate REQs) and `init_private_relay_lists` (a
/// gift-wrap query that could not reach the NIP-17 inbox relays where gift
/// wraps actually live, silently pinning defaults for the session).
pub async fn init_own_relay_lists(client: Arc<Client>) -> Result<(), String> {
    let pubkey = nostr_client::get_cached_pubkey().map_err(|_| "No signer attached")?;
    log::info!("Fetching own NIP-51 relay lists for {}", pubkey.to_hex());
    let filter = Filter::new()
        .author(pubkey)
        .kinds(nip51_lists::OWN_RELAY_LIST_KINDS.to_vec())
        .limit(64);
    let events = crate::stores::nostr_client::streaming::collect_stream_events(
        &client,
        filter,
        Duration::from_secs(10),
    )
    .await?;
    apply_own_nip51_lists(events).await;
    finalize_own_lists_applied(client).await;
    Ok(())
}

/// Initialize local relays from cache
/// Call during app init BEFORE async client init
pub fn init_local_relays_from_cache() {
    let relays = load_local_relays();
    crate::services::admission_policy::set_local_relays_mirror(&relays);
    if !relays.is_empty() {
        log::info!("Loaded {} local relays from cache", relays.len());
        *LOCAL_RELAYS.write() = relays;
    }
    let broadcast_relays = load_broadcast_relays();
    if !broadcast_relays.is_empty() {
        log::info!(
            "Loaded {} broadcast relays from cache",
            broadcast_relays.len()
        );
        *BROADCAST_RELAYS.write() = broadcast_relays;
    }
}
/// Add local relays to the client connection pool
/// Called after client init to merge local relays with other sources
pub async fn apply_local_relays_to_client(client: Arc<Client>) {
    let local_relays = LOCAL_RELAYS.peek().clone();
    crate::services::admission_policy::set_local_relays_mirror(&local_relays);
    if local_relays.is_empty() {
        return;
    }
    let blocked_relays = BLOCKED_RELAYS.peek().clone();
    log::info!("Adding {} local relays to client pool", local_relays.len());
    for relay_url in local_relays {
        let normalized = relay_url.trim_end_matches('/');
        if blocked_relays
            .iter()
            .any(|b| b.trim_end_matches('/') == normalized)
        {
            log::info!("Skipping blocked local relay: {}", relay_url);
            continue;
        }
        if !super::super::coverage::is_connectable_relay_url(&relay_url) {
            log::warn!(
                "Skipping unconnectable local relay (LOCAL_RELAYS, apply_local_relays): {}",
                relay_url
            );
            continue;
        }
        if let Ok(url) = RelayUrl::parse(&relay_url) {
            match client.add_relay(url.clone()).await {
                Ok(_) => log::info!("Added local relay: {}", relay_url),
                Err(e) => log::warn!("Failed to add local relay {}: {}", relay_url, e),
            }
        }
    }
}

/// Apply an optional NIP-51 list fetch result with defaults-if-unseeded
/// semantics: a non-empty result always wins; an empty result or an error
/// writes the defaults ONLY when the signal holds nothing (no custom list
/// was seeded from disk). A disk-seeded custom list must survive an
/// empty/failed network refresh — `persist_public_relay_lists` mirrors
/// the signal right after `init_own_relay_lists`, so clobbering it here
/// would durably replace the user's list with defaults across sessions
/// (one offline boot = defaults forever).
pub(crate) fn apply_defaults_if_unseeded(
    result: Result<Vec<String>, String>,
    signal: &GlobalSignal<Vec<String>>,
    defaults: fn() -> Vec<String>,
    label: &str,
) {
    match result {
        Ok(relays) if !relays.is_empty() => {
            log::info!("Loaded {} {} relays from Nostr", relays.len(), label);
            *signal.write() = relays;
        }
        outcome => {
            if signal.read().is_empty() {
                match outcome {
                    Err(ref e) => log::warn!("Failed to fetch {label} relays: {e}, using defaults"),
                    Ok(_) => log::info!("No {label} relays found, using defaults"),
                }
                *signal.write() = defaults();
            } else {
                match outcome {
                    Err(ref e) => {
                        log::warn!("Failed to fetch {label} relays: {e}, keeping seeded list")
                    }
                    Ok(_) => log::info!("No {label} relays found, keeping seeded list"),
                }
            }
        }
    }
}
/// Track the current real-time subscription ID for NIP-65 updates
pub static RELAY_LIST_SUBSCRIPTION_ID: GlobalSignal<Option<SubscriptionId>> =
    Signal::global(|| None);
static RELAY_LIST_SUBSCRIPTION: std::sync::LazyLock<
    std::sync::Mutex<Option<crate::stores::subscription_manager::SpawnedSubscription>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(None));

/// Non-default persistent relay sets (Mostro P2P and specialty relays).
/// Used when pruning unused `DEFAULT_RELAYS` after applying a user's NIP-65 list.
pub(super) fn is_non_default_persistent_relay(url: &RelayUrl) -> bool {
    use crate::stores::relay::specialty::p2p_urls::MOSTRO_DEFAULT_RELAYS;
    use crate::stores::relay::specialty::urls::{GIF, LIVELIER, VIDEO};

    let specialty = [VIDEO, GIF, LIVELIER];
    MOSTRO_DEFAULT_RELAYS
        .iter()
        .copied()
        .chain(specialty.iter().copied())
        .any(|p| RelayUrl::parse(p).map(|parsed| &parsed == url).unwrap_or(false))
}

/// Returns true if `url` is one of the app's persistent relay sets (defaults,
/// Mostro P2P, or specialty relays for video/GIF/radio).
pub(super) fn is_persistent_relay(url: &RelayUrl) -> bool {
    use crate::stores::relay::pool::DEFAULT_RELAYS;

    DEFAULT_RELAYS
        .iter()
        .copied()
        .any(|p| RelayUrl::parse(p).map(|parsed| &parsed == url).unwrap_or(false))
        || is_non_default_persistent_relay(url)
}

pub async fn start_relay_list_subscription() {
    let _span = crate::platform::perf::begin("nip65_sub");
    if RELAY_LIST_SUBSCRIPTION_ID.read().is_some() {
        log::debug!("Relay list subscription already active");
        return;
    }
    let old_sub = RELAY_LIST_SUBSCRIPTION
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    if let Some(old_sub) = old_sub {
        old_sub.shutdown().await;
    }
    let client = match crate::stores::nostr_client::get_client() {
        Some(c) => c,
        None => {
            log::warn!("Cannot start relay list subscription: no client");
            return;
        }
    };
    let my_pubkey_str = match crate::stores::auth_store::get_pubkey() {
        Some(pk) => pk,
        None => {
            log::warn!("Cannot start relay list subscription: not authenticated");
            return;
        }
    };
    let my_pubkey = match PublicKey::from_bech32(&my_pubkey_str)
        .or_else(|_| PublicKey::from_hex(&my_pubkey_str))
    {
        Ok(pk) => pk,
        Err(e) => {
            log::error!("Invalid pubkey for relay list subscription: {}", e);
            return;
        }
    };
    let session_gen = crate::stores::auth_store::session_generation();
    let filter = Filter::new()
        .author(my_pubkey)
        .kind(Kind::RelayList)
        .limit(1);
    let client_for_cb = client.clone();
    #[allow(clippy::arc_with_non_send_sync)]
    let is_stale: crate::stores::subscription_manager::StaleCheck = Arc::new(std::sync::Mutex::new(
        Box::new(move || !crate::stores::auth_store::session_current(session_gen)),
    ));
    #[allow(clippy::arc_with_non_send_sync)]
    let on_event: crate::stores::subscription_manager::OnEvent = Arc::new(std::sync::Mutex::new(
        Box::new(move |event: &nostr::event::Event| {
            if !crate::stores::auth_store::session_current(session_gen)
                || event.pubkey != my_pubkey
            {
                return;
            }
            let event_ts = event.created_at.as_secs();
            let current_ts = USER_RELAY_METADATA
                .peek()
                .as_ref()
                .map(|m| m.updated_at)
                .unwrap_or(0);
            if event_ts <= current_ts {
                return;
            }
            crate::stores::list_backup_guard::observe_inbound_event(event, None);
            let new_relays = parse_relay_list_event(event);
            if new_relays.is_empty() {
                return;
            }
            let client = client_for_cb.clone();
            crate::platform::spawn::spawn_forever_catch_unwind("nip65_live_apply", async move {
                if !crate::stores::auth_store::session_current(session_gen) {
                    return;
                }
                log::info!("Received newer NIP-65 relay list update (kind 10002, ts={event_ts})");
                let old_urls: HashSet<RelayUrl> = USER_RELAY_METADATA
                    .peek()
                    .clone()
                    .unwrap_or_default()
                    .relays
                    .iter()
                    .filter_map(|r| RelayUrl::parse(&r.url).ok())
                    .collect();
                let new_urls: HashSet<RelayUrl> = new_relays
                    .iter()
                    .filter_map(|r| RelayUrl::parse(&r.url).ok())
                    .collect();

                let blocked = BLOCKED_RELAYS.peek().clone();
                for relay_config in &new_relays {
                    let normalized = relay_config.url.trim_end_matches('/');
                    if blocked
                        .iter()
                        .any(|b| b.trim_end_matches('/') == normalized)
                    {
                        continue;
                    }
                    if !super::super::coverage::is_connectable_relay_url(&relay_config.url) {
                        log::warn!(
                            "Skipping unconnectable relay (live relay-list update, nip65 handler): {}",
                            relay_config.url
                        );
                        continue;
                    }
                    if let Ok(url) = RelayUrl::parse(&relay_config.url) {
                        let caps = capabilities_for_relay_config(relay_config);
                        let _ = apply_relay_with_capabilities(&client, url, caps).await;
                    }
                }

                let dm_urls: HashSet<RelayUrl> = USER_RELAY_METADATA
                    .peek()
                    .as_ref()
                    .map(|m| {
                        m.dm_relays
                            .iter()
                            .filter_map(|u| RelayUrl::parse(u).ok())
                            .collect()
                    })
                    .unwrap_or_default();
                let indexer_urls: HashSet<RelayUrl> = super::get_indexer_relay_urls()
                    .into_iter()
                    .filter_map(|u| RelayUrl::parse(&u).ok())
                    .collect();

                let to_remove: Vec<RelayUrl> = old_urls.difference(&new_urls).cloned().collect();
                for url in to_remove {
                    if is_persistent_relay(&url) {
                        continue;
                    }
                    // E11: Demote (strip READ|WRITE only) rather than force-removing
                    // relays that also serve DM inbox (`GOSSIP`) or indexer
                    // (`DISCOVERY`) roles so NIP-65 updates never sever DMs or discovery.
                    let keep_non_rw = dm_urls.contains(&url)
                        || indexer_urls.contains(&url)
                        || client.relay(&url).await.ok().flatten().is_some_and(|r| {
                            r.capabilities().load().has_any(
                                RelayCapabilities::GOSSIP | RelayCapabilities::DISCOVERY,
                            )
                        });
                    if keep_non_rw {
                        if let Ok(Some(relay)) = client.relay(&url).await {
                            let rc = relay.capabilities();
                            rc.remove(RelayCapabilities::READ | RelayCapabilities::WRITE);
                            log::info!(
                                "Demoted relay {} (stripped READ|WRITE, preserved DM/indexer role)",
                                url.as_str()
                            );
                        }
                    } else {
                        log::info!(
                            "Removing relay no longer in NIP-65 list: {}",
                            url.as_str()
                        );
                        let _ = client.remove_relay(url).force().await;
                    }
                }

                if !crate::stores::auth_store::session_current(session_gen) {
                    return;
                }
                let mut metadata = USER_RELAY_METADATA.peek().clone().unwrap_or_default();
                if event_ts <= metadata.updated_at {
                    return;
                }
                metadata.relays = new_relays;
                metadata.updated_at = event_ts;
                {
                    let _span = crate::platform::perf::begin("sigwrite:USER_RELAY_METADATA_live");
                    *USER_RELAY_METADATA.write() = Some(metadata);
                }
                crate::services::admission_policy::refresh_relay_mirrors();
                client.connect().await;
                super::super::persistence::persist_public_relay_lists();
                crate::services::search_relays::invalidate_search_relay_cache().await;
                log::info!("Invalidated search relay cache after NIP-65 update");
            });
        }),
    ));
    match crate::stores::subscription_manager::spawn_subscription_forever(
        client,
        crate::stores::subscription_manager::SubTarget::Auto(filter),
        None,
        is_stale,
        on_event,
    )
    .await
    {
        Ok(sub) => {
            if !crate::stores::auth_store::session_current(session_gen) {
                log::debug!("start_relay_list_subscription: session changed while subscribing, shutting down stale handle");
                sub.shutdown().await;
                return;
            }
            let sub_id = sub.id().clone();
            *RELAY_LIST_SUBSCRIPTION_ID.write() = Some(sub_id.clone());
            *RELAY_LIST_SUBSCRIPTION
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(sub);
            log::info!("Started relay list subscription: {:?}", sub_id);
        }
        Err(e) => {
            log::error!("Failed to start relay list subscription: {}", e);
        }
    }
}

pub async fn stop_relay_list_subscription() {
    let sub = RELAY_LIST_SUBSCRIPTION
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    if let Some(sub) = sub {
        log::info!("Stopping relay list subscription: {:?}", sub.id());
        sub.shutdown().await;
    } else {
        let existing_id = RELAY_LIST_SUBSCRIPTION_ID.peek().clone();
        if let Some(id) = existing_id
            && let Some(client) = crate::stores::nostr_client::get_client() {
                log::info!("Stopping relay list subscription: {:?}", id);
                crate::stores::subscription_manager::unsubscribe(&client, &id).await;
            }
    }
    *RELAY_LIST_SUBSCRIPTION_ID.write() = None;
}

#[cfg(test)]
mod defaults_if_unseeded_tests {
    use super::*;

    /// The defaults-if-unseeded guard: an empty or failed NIP-51 fetch must
    /// keep a custom list that was seeded from disk (otherwise the mirror
    /// persist right after would durably replace the user's list with
    /// defaults), while an unconfigured (empty) signal still receives the
    /// defaults.
    #[test]
    fn empty_or_failed_fetch_keeps_seeded_list() {
        // GlobalSignal access needs a Dioxus runtime on this thread.
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let _rt_guard = dioxus::core::RuntimeGuard::new(vdom.runtime());

        let custom = vec!["wss://custom.example".to_string()];
        let defaults = || vec!["wss://default.example".to_string()];

        // Seeded custom list + Err -> kept.
        *SEARCH_RELAYS.write() = custom.clone();
        apply_defaults_if_unseeded(Err("offline".into()), &SEARCH_RELAYS, defaults, "search");
        assert_eq!(*SEARCH_RELAYS.read(), custom);

        // Seeded custom list + Ok(empty) -> kept.
        apply_defaults_if_unseeded(Ok(Vec::new()), &SEARCH_RELAYS, defaults, "search");
        assert_eq!(*SEARCH_RELAYS.read(), custom);

        // Unconfigured + Err -> defaults.
        *FAVORITE_RELAYS.write() = Vec::new();
        apply_defaults_if_unseeded(Err("offline".into()), &FAVORITE_RELAYS, defaults, "favorite");
        assert_eq!(*FAVORITE_RELAYS.read(), defaults());

        // Network result always wins over both.
        *SEARCH_RELAYS.write() = Vec::new();
        let fetched = vec!["wss://fetched.example".to_string()];
        apply_defaults_if_unseeded(Ok(fetched.clone()), &SEARCH_RELAYS, defaults, "search");
        assert_eq!(*SEARCH_RELAYS.read(), fetched);

        // Reset globals for other tests in the process.
        *SEARCH_RELAYS.write() = Vec::new();
        *FAVORITE_RELAYS.write() = Vec::new();
    }
}

#[cfg(test)]
mod dm_relay_list_parser_tests {
    use super::*;
    use nostr::event::FinalizeEvent;

    fn inbox_event(tags: &[&[&str]]) -> nostr::event::Event {
        let keys = nostr::key::Keys::generate();
        let tags: Vec<nostr::event::Tag> = tags
            .iter()
            .map(|t| nostr::event::Tag::parse(t.iter().copied()).unwrap())
            .collect();
        nostr::event::EventBuilder::new(Kind::InboxRelays, "")
            .tags(tags)
            .finalize(&keys)
            .unwrap()
    }

    #[test]
    fn parse_dm_relay_list_accepts_nip17_relay_tags() {
        let event = inbox_event(&[&["relay", "wss://inbox.example"], &["relay", "wss://second.example"]]);
        assert_eq!(
            parse_dm_relay_list(&event),
            vec!["wss://inbox.example".to_string(), "wss://second.example".to_string()]
        );
    }

    #[test]
    fn parse_dm_relay_list_accepts_legacy_r_tags() {
        // Older clients published the NIP-65-style tag name in kind 10050.
        let event = inbox_event(&[&["r", "wss://legacy.example"]]);
        assert_eq!(parse_dm_relay_list(&event), vec!["wss://legacy.example".to_string()]);
    }

    #[test]
    fn parse_dm_relay_list_merges_and_deduplicates_both_names() {
        let event = inbox_event(&[
            &["relay", "wss://inbox.example"],
            &["r", "wss://inbox.example"],
            &["r", "ws://plain.example"],
            &["p", "63fe6318dc5856c02833f6cdd5dce7f8e6f1d47a9faf1e569e7a5bdf8b0b2c0a"],
        ]);
        // Unrelated tags are ignored; `ws://` is upgraded; the duplicate is dropped.
        assert_eq!(
            parse_dm_relay_list(&event),
            vec!["wss://inbox.example".to_string(), "wss://plain.example".to_string()]
        );
    }

    #[test]
    fn parse_dm_relay_list_ignores_other_kinds_content() {
        let event = inbox_event(&[]);
        assert!(parse_dm_relay_list(&event).is_empty());
    }
}
