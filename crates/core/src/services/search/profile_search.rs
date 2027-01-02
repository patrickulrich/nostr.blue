use nostrblue_protocol::CompactSortExt;
use super::brainstorm_observer;
use super::query_parser::format_profile_wot_search_query;
use super::search_relays::get_connected_search_relays;
use crate::services::brainstorm;
use crate::stores::nostr_client::{stream_events_from, NOSTR_CLIENT};
use crate::stores::profiles::{
    cache_profile, cache_profile_search_result, fetch_profiles_batch, get_cached_profile,
    PROFILE_CACHE,
};
use crate::stores::relay::{self, nip11_info};
use crate::stores::subscription_manager::{ReqWatcher, SubTarget};
use crate::utils::nips::nip19::parse_pubkey;
use dioxus::prelude::*;
use nostr_sdk::prelude::*;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

/// Result type for profile search
#[derive(Clone, Debug, PartialEq)]
pub struct ProfileSearchResult {
    pub pubkey: PublicKey,
    pub name: Option<String>,
    pub display_name: Option<String>,
    pub picture: Option<String>,
    pub nip05: Option<String>,
    pub is_contact: bool,
    pub is_thread_participant: bool,
    pub relevance: u32,
}
impl ProfileSearchResult {
    /// Get the display name with fallback logic
    pub fn get_display_name(&self) -> String {
        if let Some(display_name) = &self.display_name
            && !display_name.is_empty() {
                return display_name.clone();
            }
        if let Some(name) = &self.name
            && !name.is_empty() {
                return name.clone();
            }
        crate::utils::format::format_npub_short(&self.pubkey.to_hex())
    }
    /// Get the username (name field) or None
    pub fn get_username(&self) -> Option<String> {
        self.name.clone()
    }
}

/// Successful NIP-05 address resolution: the resolved profile plus any relay
/// hints advertised in the user's nostr.json document.
#[derive(Clone, Debug)]
pub struct Nip05Resolution {
    pub result: ProfileSearchResult,
    pub relays: Vec<RelayUrl>,
}

/// Minimum length for a query fragment to be treated as a hex pubkey prefix.
const HEX_PREFIX_MIN_LEN: usize = 4;

/// True when `query` (lowercased) looks like a hex pubkey fragment.
fn is_hex_fragment(query: &str) -> bool {
    query.len() >= HEX_PREFIX_MIN_LEN
        && query
            .chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
}

/// Score a profile against `query` (already lowercased). Returns 0 when the
/// profile does not match at all.
///
/// Ranking tiers (higher wins):
/// - exact `name` (500) / exact NIP-05 (450) / exact `display_name` (400)
/// - `name` prefix (300) / `display_name` prefix (280) / NIP-05 prefix (250)
/// - `name` contains (200) / `display_name` contains (180) / NIP-05 contains (150)
/// - hex pubkey prefix (100)
fn score_profile(
    query: &str,
    name: Option<&str>,
    display_name: Option<&str>,
    nip05: Option<&str>,
    pubkey_hex: &str,
) -> u32 {
    let mut score = 0u32;
    let field_score = |field: Option<&str>, exact: u32, prefix: u32, contains: u32| -> u32 {
        let Some(value) = field else {
            return 0;
        };
        let lower = value.to_lowercase();
        if lower == query {
            exact
        } else if lower.starts_with(query) {
            prefix
        } else if lower.contains(query) {
            contains
        } else {
            0
        }
    };
    score = score.max(field_score(name, 500, 300, 200));
    score = score.max(field_score(display_name, 400, 280, 180));
    // NIP-05 matching only for non-hex human queries (a hex fragment would
    // otherwise trivially "contain"-match the @domain of unrelated users).
    if !is_hex_fragment(query) {
        score = score.max(field_score(nip05, 450, 250, 150));
    }
    if is_hex_fragment(query) && pubkey_hex.starts_with(query) {
        score = score.max(100);
    }
    score
}

/// Deterministic tiebreak key: relevance desc, then display/name, then pubkey.
fn result_sort_key(result: &ProfileSearchResult) -> (std::cmp::Reverse<u32>, String, String) {
    (
        std::cmp::Reverse(result.relevance),
        result.get_display_name().to_lowercase(),
        result.pubkey.to_hex(),
    )
}

/// Search cached profiles synchronously (fast, no relay queries)
///
/// Searches through `PROFILE_CACHE`, matching on `name`, `display_name`,
/// `nip05` (case-insensitive) and hex pubkey prefixes. Thread participants
/// and contacts are boosted in ranking.
/// Returns up to `limit` results sorted by relevance with deterministic tiebreaks.
pub fn search_cached_profiles(
    query: &str,
    limit: usize,
    contact_pubkeys: &[PublicKey],
    thread_pubkeys: &[PublicKey],
) -> Vec<ProfileSearchResult> {
    if query.is_empty() {
        return Vec::new();
    }
    let query_lower = query.to_lowercase();
    let contacts: HashSet<String> = contact_pubkeys.iter().map(|p| p.to_hex()).collect();
    let thread: HashSet<String> = thread_pubkeys.iter().map(|p| p.to_hex()).collect();
    let mut results: Vec<ProfileSearchResult> = Vec::new();
    let cache = PROFILE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    for (pubkey_str, profile) in cache.iter() {
        let base = score_profile(
            &query_lower,
            profile.name.as_deref(),
            profile.display_name.as_deref(),
            profile.nip05.as_deref(),
            pubkey_str,
        );
        if base == 0 {
            continue;
        }
        let is_contact = contacts.contains(pubkey_str);
        let is_thread_participant = thread.contains(pubkey_str);
        let mut relevance = base;
        if is_thread_participant {
            relevance += 2000;
        } else if is_contact {
            relevance += 1000;
        } else {
            let wot = crate::stores::social::wot_store::wot_score(pubkey_str);
            if wot > 0 {
                relevance += u32::from(wot) * 5;
            }
        }
        let Ok(pubkey) = PublicKey::from_hex(pubkey_str) else {
            continue;
        };
        results.push(ProfileSearchResult {
            pubkey,
            name: profile.name.clone(),
            display_name: profile.display_name.clone(),
            picture: profile.picture.clone(),
            nip05: profile.nip05.clone(),
            is_contact,
            is_thread_participant,
            relevance,
        });
    }
    drop(cache);
    results.sort_compact_by_key(result_sort_key);
    results.truncate(limit);
    log::debug!(
        "Cached profile search for '{}' returned {} results",
        query,
        results.len()
    );
    results
}

/// Normalize a direct NIP-05 lookup input (`user@domain.tld` or `@domain.tld`,
/// where `@domain.tld` maps to root identifier `_@domain.tld`).
/// Returns `(name, domain, display_address)`.
pub fn normalize_nip05_lookup_address(input: &str) -> Option<(String, String, String)> {
    super::query_parser::parse_direct_nip05(input)
}

/// Validate a single NIP-05 `relays` entry: must be a public `wss://` URL
/// with no embedded credentials or private/loopback host.
pub fn validate_nip05_relay_url(raw: &str) -> Option<RelayUrl> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 512 {
        return None;
    }
    let parsed_url = url::Url::parse(trimmed).ok()?;
    if !parsed_url.scheme().eq_ignore_ascii_case("wss") {
        return None;
    }
    if !parsed_url.username().is_empty() || parsed_url.password().is_some() {
        return None;
    }
    match parsed_url.host() {
        Some(url::Host::Domain(domain))
            if crate::utils::validation::is_public_hostname(domain) => {}
        _ => return None,
    }
    RelayUrl::parse(trimmed).ok()
}

/// Parse a NIP-05 `.well-known/nostr.json` document with strict validation:
/// - `names[name]` must be an exact 64-char ASCII hex secp256k1 pubkey;
/// - Each `relays[pubkey]` entry is validated individually as a public `wss://`
///   relay URL (bad entries are skipped without discarding valid entries).
pub fn parse_nip05_json_strict(
    name: &str,
    raw_json: &str,
) -> std::result::Result<(PublicKey, Vec<RelayUrl>), String> {
    let json: serde_json::Value =
        serde_json::from_str(raw_json).map_err(|e| format!("NIP-05 JSON parse failed: {e}"))?;
    let names_obj = json
        .get("names")
        .and_then(|v| v.as_object())
        .ok_or_else(|| "NIP-05 document missing 'names' object".to_string())?;

    let raw_pk = names_obj
        .get(name)
        .or_else(|| {
            names_obj
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v)
        })
        .and_then(|v| v.as_str())
        .ok_or_else(|| format!("NIP-05 name '{name}' not found"))?;

    if raw_pk.len() != 64 || !raw_pk.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("NIP-05 pubkey must be a 64-character hex string".to_string());
    }
    let pubkey = PublicKey::from_hex(raw_pk)
        .map_err(|e| format!("NIP-05 pubkey is not a valid secp256k1 key: {e}"))?;
    pubkey
        .xonly()
        .map_err(|e| format!("NIP-05 pubkey is not a valid secp256k1 curve point: {e}"))?;
    let pk_hex = pubkey.to_hex();

    let mut relays: Vec<RelayUrl> = Vec::new();
    let mut seen_relays: HashSet<String> = HashSet::new();
    if let Some(relays_obj) = json.get("relays").and_then(|v| v.as_object())
        && let Some(entries) = relays_obj
            .get(&pk_hex)
            .or_else(|| {
                relays_obj
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(&pk_hex))
                    .map(|(_, v)| v)
            })
            .and_then(|v| v.as_array())
    {
        for entry in entries {
            if relays.len() >= 16 {
                break;
            }
            if let Some(raw_url) = entry.as_str()
                && let Some(validated) = validate_nip05_relay_url(raw_url)
                && seen_relays.insert(validated.to_string())
            {
                relays.push(validated);
            }
        }
    }

    Ok((pubkey, relays))
}

/// Resolve a full NIP-05 address (`user@domain.tld` or `@domain.tld`, mapped
/// to `_@domain.tld`) via the domain's well-known `nostr.json` document with
/// strict 64-hex pubkey validation and per-entry `wss://` relay validation.
///
/// On success the resolved profile is written into `PROFILE_CACHE` (minimal
/// metadata) so subsequent cache scans match it.
pub async fn resolve_nip05_profile(
    address: &str,
) -> std::result::Result<Option<Nip05Resolution>, String> {
    // Respect native full-proxy mode so background typeahead never leaks
    // third-party domain probes.
    if crate::platform::http::is_full_proxy_active() {
        return Ok(None);
    }
    let Some((norm_name, norm_domain, display_addr)) = normalize_nip05_lookup_address(address) else {
        return Ok(None);
    };
    let canonical = format!("{norm_name}@{norm_domain}");
    let parsed = Nip05Address::parse(&canonical).map_err(|e| e.to_string())?;
    let _ = crate::utils::validation::validate_public_domain(parsed.domain())?;
    let url = parsed.url().to_string();
    let _ = crate::platform::http::validate_outbound_url(&url, true)?;

    let client = crate::platform::http::http_client().map_err(|e| e.to_string())?;
    let req = client
        .get(&url)
        .header("Accept", "application/json");
    let resp = crate::platform::http::send_with_timeout(req, "fetch NIP-05 profile").await?;
    if !resp.status().is_success() {
        return Ok(None);
    }
    const MAX_NIP05_BODY_BYTES: usize = 512 * 1024;
    let body = crate::platform::http::read_response_text_bounded(resp, MAX_NIP05_BODY_BYTES)
        .await
        .map_err(|e| format!("NIP-05 body read failed: {e}"))?;
    let (pubkey, relays) = parse_nip05_json_strict(parsed.name(), &body)?;

    let pk_hex = pubkey.to_hex();
    let name = parsed.name().to_string();
    let cached = get_cached_profile(&pk_hex);
    if cached.is_none() {
        let minimal_metadata = Metadata {
            name: Some(name.clone()),
            nip05: Some(display_addr.clone()),
            ..Default::default()
        };
        cache_profile(&pk_hex, &minimal_metadata, None);
    }

    Ok(Some(Nip05Resolution {
        result: ProfileSearchResult {
            pubkey,
            name: cached
                .as_ref()
                .and_then(|p| p.name.clone())
                .or(Some(name)),
            display_name: cached.as_ref().and_then(|p| p.display_name.clone()),
            picture: cached.as_ref().and_then(|p| p.picture.clone()),
            nip05: cached
                .as_ref()
                .and_then(|p| p.nip05.clone())
                .or(Some(display_addr)),
            is_contact: false,
            is_thread_participant: false,
            relevance: 10_000,
        },
        relays,
    }))
}

/// Native `nostrdb` profile prefix search executed inside `tokio::task::spawn_blocking`
/// so LMDB cursor reads never block the UI executor.
///
/// Deduplicates pubkeys with `HashSet`, enforces `PolicyNdbDatabase` (deleted /
/// expired / vanished / wiped suppression) + cached mute/block exclusion, and
/// filters trailing cursor misses via `score_profile(...) > 0`.
#[cfg(feature = "native")]
pub async fn search_ndb_profiles(
    query: &str,
    limit: usize,
    contact_set: &HashSet<String>,
) -> Vec<ProfileSearchResult> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let Some(ndb) = crate::stores::ndb::get_ndb().cloned() else {
        return Vec::new();
    };
    let query_owned = trimmed.to_string();
    let query_lower = trimmed.to_lowercase();
    let search_cap = (limit.saturating_mul(4)).clamp(32, 256) as u32;

    let raw_hits = tokio::task::spawn_blocking(move || {
        let Ok(txn) = nostrdb::Transaction::new(&ndb) else {
            return Vec::new();
        };
        let Ok(pk_refs) = ndb.search_profile(&txn, &query_owned, search_cap) else {
            return Vec::new();
        };
        let mut seen: HashSet<[u8; 32]> = HashSet::with_capacity(pk_refs.len());
        let mut matched = Vec::new();

        for pk_bytes in pk_refs {
            if !seen.insert(*pk_bytes) {
                continue;
            }
            let Ok(pubkey) = PublicKey::from_slice(pk_bytes) else {
                continue;
            };
            let Ok(profile_rec) = ndb.get_profile_by_pubkey(&txn, pk_bytes) else {
                continue;
            };
            // Enforce PolicyNdbDatabase (NIP-09 deleted, NIP-40 expired, NIP-62 vanished, pre-wipe).
            let note_key = nostrdb::NoteKey::new(profile_rec.record().note_key());
            let suppressed = match ndb.get_note_by_key(&txn, note_key) {
                Ok(note) => {
                    let mut tags: Vec<Vec<String>> = Vec::new();
                    for tag in note.tags().iter() {
                        let row: Vec<String> = tag
                            .into_iter()
                            .map(|s| match s.variant() {
                                nostrdb::NdbStrVariant::Id(id) => {
                                    EventId::from_byte_array(*id).to_hex()
                                }
                                nostrdb::NdbStrVariant::Str(s) => s.to_string(),
                            })
                            .collect();
                        tags.push(row);
                    }
                    let kind = u16::try_from(note.kind()).unwrap_or(0);
                    crate::stores::ndb::policy_db::is_note_data_suppressed_by_policy(
                        note.id(),
                        note.pubkey(),
                        kind,
                        note.created_at(),
                        &tags,
                    )
                }
                Err(_) => crate::stores::ndb::policy_db::is_note_data_suppressed_by_policy(
                    &[0u8; 32],
                    pk_bytes,
                    0,
                    0,
                    &[],
                ),
            };
            if suppressed {
                continue;
            }

            let Some(profile) = profile_rec.record().profile() else {
                continue;
            };
            let name = profile
                .name()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let display_name = profile
                .display_name()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let picture = profile
                .picture()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let nip05 = profile
                .nip05()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);

            let pk_hex = pubkey.to_hex();
            let base = score_profile(
                &query_lower,
                name.as_deref(),
                display_name.as_deref(),
                nip05.as_deref(),
                &pk_hex,
            );
            if base == 0 {
                continue;
            }
            matched.push((pubkey, pk_hex, name, display_name, picture, nip05, base));
        }
        matched
    })
    .await
    .unwrap_or_default();

    let mut out = Vec::with_capacity(raw_hits.len());
    for (pubkey, pk_hex, name, display_name, picture, nip05, base) in raw_hits {
        if crate::stores::social::content_policy::is_author_blocked_cached(&pk_hex) {
            continue;
        }
        let is_contact = contact_set.contains(&pk_hex);
        let mut relevance = base;
        if is_contact {
            relevance += 1000;
        } else {
            let wot = crate::stores::social::wot_store::wot_score(&pk_hex);
            if wot > 0 {
                relevance += u32::from(wot) * 5;
            }
        }
        out.push(ProfileSearchResult {
            pubkey,
            name,
            display_name,
            picture,
            nip05,
            is_contact,
            is_thread_participant: false,
            relevance,
        });
    }
    out.sort_compact_by_key(result_sort_key);
    out.truncate(limit);
    out
}

/// Build a search result from a kind 0 event, writing it into `PROFILE_CACHE`
/// (guarded: only rich results, only strictly-newer than the incumbent) so
/// subsequent cache scans (and any memo keyed on `PROFILE_CACHE_VERSION`)
/// pick it up. Returns `None` when the event content is not valid metadata.
fn ingest_metadata_event(
    event: &nostr::event::Event,
    contacts: &HashSet<String>,
) -> Option<ProfileSearchResult> {
    let metadata = Metadata::from_json(&event.content).ok()?;
    let pubkey_hex = event.pubkey.to_hex();
    cache_profile_search_result(
        &pubkey_hex,
        &metadata,
        Some(event.created_at.as_secs()),
    );
    Some(ProfileSearchResult {
        pubkey: event.pubkey,
        name: metadata.name.clone(),
        display_name: metadata.display_name.clone(),
        picture: metadata.picture.clone(),
        nip05: metadata.nip05.clone(),
        is_contact: contacts.contains(&pubkey_hex),
        is_thread_participant: false,
        relevance: 0,
    })
}

/// Monotonically decreasing relevance score for Web-of-Trust ranked profile
/// hits (0-based `rank_idx`). Earlier positions always outscore later ones.
pub(crate) fn wot_rank_score(rank_idx: usize, is_contact: bool, local_score: u32) -> u32 {
    let base = 5_000u32
        .saturating_sub((rank_idx as u32).saturating_mul(25))
        .max(200);
    base.saturating_add(if is_contact { 1_000 } else { 0 })
        .saturating_add(local_score)
}

/// Monotonically decreasing relevance score for generic NIP-50 profile search
/// relay hits (never inverted `10 + received`).
pub(crate) fn generic_relay_rank_score(rank_idx: usize, is_contact: bool, local_score: u32) -> u32 {
    let base = 400u32
        .saturating_sub((rank_idx as u32).saturating_mul(5))
        .max(10);
    base.saturating_add(if is_contact { 1_000 } else { 0 })
        .saturating_add(local_score)
}

type RelayFilterTargets = Vec<(RelayUrl, Vec<Filter>)>;

/// Partition connected search relays into WoT-capable vs generic NIP-50 targets
/// with dialect-appropriate kind-0 filters.
fn build_profile_relay_targets(
    query: &str,
    limit: usize,
    search_urls: &[String],
    observer_hex: Option<&str>,
) -> (RelayFilterTargets, RelayFilterTargets) {
    let cap = limit.min(100);
    let wot_query = format_profile_wot_search_query(query, observer_hex, false);
    let wot_filter = Filter::new()
        .kind(Kind::Metadata)
        .search(wot_query)
        .limit(cap);
    let std_filter = Filter::new()
        .kind(Kind::Metadata)
        .search(query)
        .limit(cap);

    let mut wot_targets = Vec::new();
    let mut generic_targets = Vec::new();
    for url_str in search_urls {
        let Ok(url) = RelayUrl::parse(url_str) else {
            continue;
        };
        if nip11_info::supports_wot_observer(url_str) {
            wot_targets.push((url, vec![wot_filter.clone()]));
        } else {
            generic_targets.push((url, vec![std_filter.clone()]));
        }
    }
    (wot_targets, generic_targets)
}

/// Stream NIP-50 profile search results as they arrive from the search relays.
///
/// Subscribes with auto-close (exit after `limit` events or 1200ms idle,
/// 3s hard cap) and fans each matching kind 0 event into `PROFILE_CACHE`
/// (so `use_memo`-based typeahead lists live-fill) plus the `on_event`
/// callback in monotonically decreasing WoT rank order.
pub async fn stream_profile_search(
    query: &str,
    limit: usize,
    contacts: &[PublicKey],
    mut on_event: impl FnMut(ProfileSearchResult),
) -> std::result::Result<usize, String> {
    let client = (*NOSTR_CLIENT.read()).clone().ok_or("Nostr client not initialized")?;
    let search_urls = get_connected_search_relays(&client).await;
    if search_urls.is_empty() {
        return Ok(0);
    }
    let contact_set: HashSet<String> = contacts.iter().map(|p| p.to_hex()).collect();
    let query_lower = query.to_lowercase();
    let user_configured = relay::is_search_relays_user_configured();
    let brainstorm_enabled = brainstorm_observer::is_brainstorm_wot_enabled();

    let has_wot = search_urls
        .iter()
        .any(|u| nip11_info::supports_wot_observer(u));
    let observer_hex = if has_wot && (brainstorm_enabled || user_configured) {
        Some(
            brainstorm_observer::resolve_effective_observer(true)
                .await
                .observer_hex()
                .to_string(),
        )
    } else {
        None
    };

    let (wot_targets, generic_targets) =
        build_profile_relay_targets(query, limit.min(50), &search_urls, observer_hex.as_deref());

    // Keep WoT-ranked relays and generic NIP-50 relays on separate ReqWatcher
    // streams so generic relays NEVER inherit `wot_rank_score` when both are
    // configured simultaneously.
    let (active_wot, active_generic) = if user_configured {
        (wot_targets, generic_targets)
    } else if brainstorm_enabled && !wot_targets.is_empty() {
        (wot_targets, Vec::new())
    } else {
        (Vec::new(), generic_targets)
    };

    if active_wot.is_empty() && active_generic.is_empty() {
        return Ok(0);
    }

    let max_events = limit.min(50);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(bool, nostr::event::Event)>();

    let wot_watch = if !active_wot.is_empty() {
        Some(
            ReqWatcher::open(
                client.clone(),
                SubTarget::Targeted(active_wot),
                None,
                "profile search (wot)",
            )
            .await?,
        )
    } else {
        None
    };
    let generic_watch = if !active_generic.is_empty() {
        Some(
            ReqWatcher::open(
                client,
                SubTarget::Targeted(active_generic),
                None,
                "profile search (generic)",
            )
            .await?,
        )
    } else {
        None
    };

    let wot_fut = {
        let tx = tx.clone();
        async move {
            if let Some(mut watch) = wot_watch {
                let mut count = 0usize;
                let (_, _) = watch
                    .wait_with_idle(
                        Duration::from_secs(3),
                        Duration::from_millis(1200),
                        move |event: nostr::event::Event| {
                            let done = if event.kind == Kind::Metadata {
                                count += 1;
                                tx.send((true, event)).is_err() || count >= max_events
                            } else {
                                false
                            };
                            async move { if done { Some(()) } else { None } }
                        },
                    )
                    .await;
                watch.close().await;
            }
        }
    };

    let generic_fut = {
        let tx = tx.clone();
        async move {
            if let Some(mut watch) = generic_watch {
                let mut count = 0usize;
                let (_, _) = watch
                    .wait_with_idle(
                        Duration::from_secs(3),
                        Duration::from_millis(1200),
                        move |event: nostr::event::Event| {
                            let done = if event.kind == Kind::Metadata {
                                count += 1;
                                tx.send((false, event)).is_err() || count >= max_events
                            } else {
                                false
                            };
                            async move { if done { Some(()) } else { None } }
                        },
                    )
                    .await;
                watch.close().await;
            }
        }
    };
    drop(tx);

    let mut received = 0usize;
    let mut wot_rank_idx = 0usize;
    let mut generic_rank_idx = 0usize;
    let mut seen_pubkeys: HashSet<PublicKey> = HashSet::new();

    let consume_fut = async {
        while let Some((is_wot_origin, event)) = rx.recv().await {
            if received >= max_events {
                break;
            }
            if !seen_pubkeys.insert(event.pubkey) {
                continue;
            }
            let Some(mut result) = ingest_metadata_event(&event, &contact_set) else {
                continue;
            };
            received += 1;
            let local = score_profile(
                &query_lower,
                result.name.as_deref(),
                result.display_name.as_deref(),
                result.nip05.as_deref(),
                &event.pubkey.to_hex(),
            );
            result.relevance = if is_wot_origin {
                let idx = wot_rank_idx;
                wot_rank_idx += 1;
                wot_rank_score(idx, result.is_contact, local)
            } else {
                let idx = generic_rank_idx;
                generic_rank_idx += 1;
                generic_relay_rank_score(idx, result.is_contact, local)
            };
            on_event(result);
        }
    };

    let _ = tokio::join!(wot_fut, generic_fut, consume_fut);
    Ok(received)
}

/// Search profiles by query string (async, includes rank-preserving NIP-50
/// streaming + Brainstorm ORE `/search/pubkeys` fallback with batch kind-0
/// hydration).
///
/// Tracks, in order:
/// 1. Identifier short-circuit: npub/nprofile/hex via `parse_pubkey`
/// 2. Cached profiles from `PROFILE_CACHE`
/// 3. Rank-preserving NIP-50 streaming on connected search relays (upgrading
///    cached entries with WoT rank bonuses so server trust rank survives)
/// 4. Brainstorm ORE `/search/pubkeys` HTTP fallback + batch kind-0 hydration
///    when Brainstorm WoT is enabled and relay hits do not fill `limit`
pub async fn search_profiles(
    query: &str,
    limit: usize,
    query_relays: bool,
) -> std::result::Result<Vec<ProfileSearchResult>, String> {
    if query.is_empty() {
        return Ok(Vec::new());
    }

    if let Some(pk) = parse_pubkey(query) {
        if let Ok(profile) = crate::stores::profiles::fetch_profile(pk.to_hex()).await {
            let metadata = crate::stores::profiles::profile_to_metadata(&profile);
            cache_profile_search_result(&pk.to_hex(), &metadata, None);
            let contact_pubkeys: HashSet<PublicKey> =
                get_contact_pubkeys().await.into_iter().collect();
            return Ok(vec![ProfileSearchResult {
                pubkey: pk,
                name: metadata.name.clone(),
                display_name: metadata.display_name.clone(),
                picture: metadata.picture.clone(),
                nip05: metadata.nip05.clone(),
                is_contact: contact_pubkeys.contains(&pk),
                is_thread_participant: false,
                relevance: 10000,
            }]);
        }
        return Ok(vec![ProfileSearchResult {
            pubkey: pk,
            name: None,
            display_name: None,
            picture: None,
            nip05: None,
            is_contact: false,
            is_thread_participant: false,
            relevance: 5000,
        }]);
    }

    let client_opt = NOSTR_CLIENT.peek().clone();
    let client = match client_opt {
        Some(c) => c,
        None => return Err("Nostr client not initialized".to_string()),
    };
    let contact_pubkeys = get_contact_pubkeys().await;
    let contact_set: HashSet<String> = contact_pubkeys.iter().map(|p| p.to_hex()).collect();
    let mut results = search_cached_profiles(query, limit, &contact_pubkeys, &[]);

    // Merge deep local DB profile hits (native `nostrdb::Ndb::search_profile`
    // off the UI thread, or web `nostr-sqlite` kind-0 query).
    let mut local_seen: HashSet<PublicKey> = results.iter().map(|r| r.pubkey).collect();
    #[cfg(feature = "native")]
    {
        for hit in search_ndb_profiles(query, limit, &contact_set).await {
            if local_seen.insert(hit.pubkey) {
                results.push(hit);
            }
        }
    }
    #[cfg(not(feature = "native"))]
    if results.len() < limit && query.chars().count() >= 2 {
        let query_lower_local = query.to_lowercase();
        let db_filter = Filter::new()
            .kind(Kind::Metadata)
            .search(query)
            .limit(limit.saturating_mul(4).max(32));
        if let Ok(events) = client.database().query(db_filter).await {
            for ev in events {
                if !local_seen.insert(ev.pubkey) {
                    continue;
                }
                let pk_hex = ev.pubkey.to_hex();
                if crate::stores::social::content_policy::is_author_blocked_cached(&pk_hex) {
                    continue;
                }
                let Some(mut parsed) = ingest_metadata_event(&ev, &contact_set) else {
                    continue;
                };
                let base = score_profile(
                    &query_lower_local,
                    parsed.name.as_deref(),
                    parsed.display_name.as_deref(),
                    parsed.nip05.as_deref(),
                    &pk_hex,
                );
                if base == 0 {
                    continue;
                }
                parsed.relevance = base + if parsed.is_contact { 1000 } else { 0 };
                results.push(parsed);
            }
        }
    }

    // Direct NIP-05 lookup (`user@domain.tld` or `@domain.tld`) when relay/network lookup is enabled.
    if query_relays && normalize_nip05_lookup_address(query).is_some()
        && let Ok(Some(resolution)) = resolve_nip05_profile(query).await
    {
        let mut nip05_res = resolution.result;
        let pk_hex = nip05_res.pubkey.to_hex();
        if let Ok(full_profile) = crate::stores::profiles::fetch_profile(pk_hex.clone()).await {
            let meta = crate::stores::profiles::profile_to_metadata(&full_profile);
            cache_profile_search_result(&pk_hex, &meta, None);
            if meta.name.is_some() {
                nip05_res.name = meta.name;
            }
            if meta.display_name.is_some() {
                nip05_res.display_name = meta.display_name;
            }
            if meta.picture.is_some() {
                nip05_res.picture = meta.picture;
            }
            if meta.nip05.is_some() {
                nip05_res.nip05 = meta.nip05;
            }
        }
        nip05_res.is_contact = contact_set.contains(&pk_hex);
        nip05_res.relevance = 10_000;
        if let Some(existing) = results.iter_mut().find(|r| r.pubkey == nip05_res.pubkey) {
            *existing = nip05_res;
        } else {
            results.insert(0, nip05_res);
        }
    }

    if query_relays && query.chars().count() >= 2 {
        let query_lower = query.to_lowercase();
        let search_urls = get_connected_search_relays(&client).await;
        let user_configured = relay::is_search_relays_user_configured();
        let brainstorm_enabled = brainstorm_observer::is_brainstorm_wot_enabled();

        let has_wot = search_urls
            .iter()
            .any(|u| nip11_info::supports_wot_observer(u));
        let observer = if has_wot || brainstorm_enabled {
            Some(brainstorm_observer::resolve_effective_observer(true).await)
        } else {
            None
        };
        let observer_hex = observer.as_ref().map(|o| o.observer_hex());

        let (wot_targets, generic_targets) =
            build_profile_relay_targets(query, limit, &search_urls, observer_hex);

        // Build index for O(1) upgrades when a WoT hit matches an already-cached profile.
        let mut by_pubkey: HashMap<PublicKey, usize> = results
            .iter()
            .enumerate()
            .map(|(i, r)| (r.pubkey, i))
            .collect();

        let mut ingest_stream_events =
            |events: Vec<nostr::event::Event>, is_wot: bool, results: &mut Vec<ProfileSearchResult>| {
                let mut rank_idx = 0usize;
                let mut seen_in_group: HashSet<PublicKey> = HashSet::new();
                for event in events {
                    if event.kind != Kind::Metadata || !seen_in_group.insert(event.pubkey) {
                        continue;
                    }
                    if rank_idx >= limit {
                        break;
                    }
                    let Some(mut parsed) = ingest_metadata_event(&event, &contact_set) else {
                        continue;
                    };
                    let local = score_profile(
                        &query_lower,
                        parsed.name.as_deref(),
                        parsed.display_name.as_deref(),
                        parsed.nip05.as_deref(),
                        &event.pubkey.to_hex(),
                    );
                    let score = if is_wot {
                        wot_rank_score(rank_idx, parsed.is_contact, local)
                    } else {
                        generic_relay_rank_score(rank_idx, parsed.is_contact, local)
                    };
                    rank_idx += 1;

                    if let Some(&idx) = by_pubkey.get(&parsed.pubkey) {
                        if score > results[idx].relevance {
                            results[idx].relevance = score;
                        }
                        if results[idx].picture.is_none() {
                            results[idx].picture = parsed.picture;
                        }
                        if results[idx].nip05.is_none() {
                            results[idx].nip05 = parsed.nip05;
                        }
                    } else {
                        parsed.relevance = score;
                        let pos = results.len();
                        by_pubkey.insert(parsed.pubkey, pos);
                        results.push(parsed);
                    }
                }
                rank_idx
            };

        let mut relay_hits = 0usize;
        if user_configured {
            if !wot_targets.is_empty() {
                let mut wot_events = Vec::new();
                if let Err(e) = stream_events_from(
                    &client,
                    SubTarget::Targeted(wot_targets),
                    Duration::from_secs(4),
                    |_, ev| {
                        if ev.kind == Kind::Metadata && wot_events.len() < limit {
                            wot_events.push(ev);
                        }
                    },
                )
                .await
                {
                    log::warn!("WoT profile search stream failed: {e}");
                }
                relay_hits += ingest_stream_events(wot_events, true, &mut results);
            }
            if !generic_targets.is_empty() {
                let mut gen_events = Vec::new();
                if let Err(e) = stream_events_from(
                    &client,
                    SubTarget::Targeted(generic_targets),
                    Duration::from_secs(4),
                    |_, ev| {
                        if ev.kind == Kind::Metadata && gen_events.len() < limit {
                            gen_events.push(ev);
                        }
                    },
                )
                .await
                {
                    log::warn!("Generic profile search stream failed: {e}");
                }
                relay_hits += ingest_stream_events(gen_events, false, &mut results);
            }
        } else {
            if brainstorm_enabled && !wot_targets.is_empty() {
                let mut wot_events = Vec::new();
                if let Err(e) = stream_events_from(
                    &client,
                    SubTarget::Targeted(wot_targets),
                    Duration::from_secs(4),
                    |_, ev| {
                        if ev.kind == Kind::Metadata && wot_events.len() < limit {
                            wot_events.push(ev);
                        }
                    },
                )
                .await
                {
                    log::warn!("Brainstorm profile search stream failed: {e}");
                }
                relay_hits += ingest_stream_events(wot_events, true, &mut results);
            }
            if relay_hits == 0 && !generic_targets.is_empty() {
                let mut gen_events = Vec::new();
                if let Err(e) = stream_events_from(
                    &client,
                    SubTarget::Targeted(generic_targets),
                    Duration::from_secs(4),
                    |_, ev| {
                        if ev.kind == Kind::Metadata && gen_events.len() < limit {
                            gen_events.push(ev);
                        }
                    },
                )
                .await
                {
                    log::warn!("Fallback profile search stream failed: {e}");
                }
                relay_hits += ingest_stream_events(gen_events, false, &mut results);
            }
        }

        // ORE HTTP fallback: when Brainstorm WoT is enabled and relay streaming
        // returned fewer than `limit` hits (e.g. search relay unreachable or
        // sparse results), query `/search/pubkeys` and batch-hydrate kind-0 profiles.
        if brainstorm_enabled && relay_hits < limit && query.chars().count() >= 2 {
            let pov = observer.as_ref().and_then(|o| o.ore_pov());
            match brainstorm::search_pubkeys(query, limit, pov, true).await {
                Ok(outcome) => {
                    if outcome.pov_unprovisioned
                        && let Some(user_hex) = pov
                    {
                        brainstorm_observer::mark_pov_unprovisioned(user_hex);
                    }
                    let ranked = outcome.data.results;
                    let missing_hexes: Vec<String> = ranked
                        .iter()
                        .filter(|r| get_cached_profile(&r.pubkey).is_none())
                        .map(|r| r.pubkey.clone())
                        .take(limit)
                        .collect();
                    let hydrated = if !missing_hexes.is_empty() {
                        fetch_profiles_batch(missing_hexes).await.unwrap_or_default()
                    } else {
                        HashMap::new()
                    };

                    for (rank_idx, entry) in ranked.iter().take(limit).enumerate() {
                        let Ok(pk) = PublicKey::from_hex(&entry.pubkey) else {
                            continue;
                        };
                        let cached = get_cached_profile(&entry.pubkey)
                            .or_else(|| hydrated.get(&entry.pubkey).cloned());
                        let is_contact = contact_set.contains(&entry.pubkey);
                        let local = score_profile(
                            &query_lower,
                            cached.as_ref().and_then(|p| p.name.as_deref()),
                            cached.as_ref().and_then(|p| p.display_name.as_deref()),
                            cached.as_ref().and_then(|p| p.nip05.as_deref()),
                            &entry.pubkey,
                        );
                        let score = wot_rank_score(rank_idx, is_contact, local);
                        if let Some(&idx) = by_pubkey.get(&pk) {
                            if score > results[idx].relevance {
                                results[idx].relevance = score;
                            }
                        } else {
                            let pos = results.len();
                            by_pubkey.insert(pk, pos);
                            results.push(ProfileSearchResult {
                                pubkey: pk,
                                name: cached.as_ref().and_then(|p| p.name.clone()),
                                display_name: cached.as_ref().and_then(|p| p.display_name.clone()),
                                picture: cached.as_ref().and_then(|p| p.picture.clone()),
                                nip05: cached.as_ref().and_then(|p| p.nip05.clone()),
                                is_contact,
                                is_thread_participant: false,
                                relevance: score,
                            });
                        }
                    }
                }
                Err(e) => {
                    log::debug!("Brainstorm ORE profile fallback skipped: {e}");
                }
            }
        }
    }

    results.sort_compact_by_key(result_sort_key);
    results.truncate(limit);
    log::debug!(
        "Profile search for '{}' returned {} results",
        query,
        results.len()
    );
    Ok(results)
}
/// Get contact list public keys
pub async fn get_contact_pubkeys() -> Vec<PublicKey> {
    let client_opt = (*NOSTR_CLIENT.read()).clone();
    let client = match client_opt {
        Some(c) => c,
        None => return Vec::new(),
    };
    if let Some(pubkey_str) = crate::stores::auth_store::get_pubkey()
        && let Ok(pk) = PublicKey::from_hex(&pubkey_str)
            && let Ok(pubkeys) =
                crate::utils::sdk_compat::db_contacts_public_keys(&client, pk).await
                && !pubkeys.is_empty() {
                    log::debug!(
                        "Loaded {} contact pubkeys from SDK database",
                        pubkeys.len()
                    );
                    return pubkeys.into_iter().collect();
                }
    // 0.45 removed `Client::get_contact_list_public_keys` — fetch the own
    // kind 3 contact list and extract the p-tag pubkeys inline.
    let Some(pubkey_str) = crate::stores::auth_store::get_pubkey() else {
        return Vec::new();
    };
    let Ok(pk) = PublicKey::from_hex(&pubkey_str) else {
        return Vec::new();
    };
    let filter = Filter::new()
        .author(pk)
        .kind(Kind::ContactList)
        .limit(1);
    match crate::stores::nostr_client::fetch_with_client(
        &client,
        crate::stores::nostr_client::FetchTarget::Auto(vec![filter]),
        crate::stores::nostr_client::FetchProfile::Ui,
    )
    .await
    {
        Ok(events) => events
            .into_iter()
            .flat_map(|e| e.tags.public_keys().collect::<Vec<_>>())
            .collect(),
        Err(e) => {
            log::warn!("Failed to fetch contact list: {}", e);
            Vec::new()
        }
    }
}

/// Get the user's relay URLs (for nprofile mention hints).
/// Caller (cashu payment requests) is feature-gated; keep on all platforms.
#[cfg(feature = "cashu")]
pub async fn get_user_relays() -> Vec<String> {
    let client_opt = (*NOSTR_CLIENT.read()).clone();
    let client = match client_opt {
        Some(c) => c,
        None => return get_default_relays(),
    };
    let relays = client.relays().await;
    let relay_urls: Vec<String> = relays
        .into_keys()
        .map(|url| url.to_string())
        .take(3)
        .collect();
    if relay_urls.is_empty() {
        get_default_relays()
    } else {
        relay_urls
    }
}

/// Get default relay URLs
#[cfg(feature = "cashu")]
fn get_default_relays() -> Vec<String> {
    vec![
        "wss://relay.damus.io".to_string(),
        "wss://nos.lol".to_string(),
        "wss://relay.snort.social".to_string(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_hex_fragment_detection() {
        assert!(is_hex_fragment("abcd"));
        assert!(is_hex_fragment("abc123"));
        assert!(!is_hex_fragment("abc")); // too short
        assert!(!is_hex_fragment("nostr"));
        assert!(!is_hex_fragment("user@domain.com"));
    }

    #[test]
    fn score_exact_beats_prefix_beats_contains() {
        let hex = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        assert_eq!(score_profile("bob", Some("bob"), None, None, hex), 500);
        assert_eq!(score_profile("bo", Some("bob"), None, None, hex), 300);
        assert_eq!(score_profile("ob", Some("bob"), None, None, hex), 200);
        assert_eq!(score_profile("zzz", Some("bob"), None, None, hex), 0);
    }

    #[test]
    fn score_display_name_and_nip05_tiers() {
        let hex = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        // display_name exact/prefix/contains
        assert_eq!(score_profile("zoe", None, Some("Zoe"), None, hex), 400);
        assert_eq!(score_profile("zo", None, Some("Zoe"), None, hex), 280);
        assert_eq!(score_profile("oe", None, Some("Zoe"), None, hex), 180);
        // nip05 exact (query incl. @domain)/prefix/contains
        assert_eq!(score_profile("zoe@nostr.com", None, None, Some("zoe@nostr.com"), hex), 450);
        assert_eq!(score_profile("zoe@no", None, None, Some("zoe@nostr.com"), hex), 250);
        assert_eq!(score_profile("str.com", None, None, Some("zoe@nostr.com"), hex), 150);
    }

    #[test]
    fn score_hex_prefix_matches_pubkey() {
        let hex = "abcdef1234abcdef1234abcdef1234abcdef1234abcdef1234abcdef1234abcdef";
        assert_eq!(score_profile("abcdef12", None, None, None, hex), 100);
        assert_eq!(score_profile("abcdef123", None, None, None, hex), 100);
        assert_eq!(score_profile("ffff0000", None, None, None, hex), 0);
        // hex fragments do not nip05-match the domain of unrelated users
        assert_eq!(score_profile("nostr", None, None, Some("zoe@nostr.com"), hex), 150); // "nostr" is not hex ('s','t','r' invalid) → nip05 contains applies
    }

    #[test]
    fn score_hex_fragment_does_not_nip05_match() {
        let hex = "abcdef1234abcdef1234abcdef1234abcdef1234abcdef1234abcdef1234abcdef";
        // "cafe" is a valid hex fragment; it must NOT substring-match nip05 domains
        let nip05_only = score_profile("cafe", None, None, Some("zoe@cafe.com"), hex);
        assert_eq!(nip05_only, 0);
    }

    #[test]
    fn score_is_case_insensitive() {
        let hex = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        // Callers pass an already-lowercased query; field matching is case-insensitive.
        assert_eq!(score_profile("bob", Some("Bob"), None, None, hex), 500);
        assert_eq!(score_profile("bob", Some("BOB"), None, None, hex), 500);
        assert_eq!(score_profile("bob", Some("bob"), None, None, hex), 500);
    }

    #[test]
    fn deterministic_tiebreak() {
        let key_a = |relevance: u32| -> (std::cmp::Reverse<u32>, String, String) {
            (std::cmp::Reverse(relevance), "alice".to_string(), "aa".to_string())
        };
        let key_b = |relevance: u32| -> (std::cmp::Reverse<u32>, String, String) {
            (std::cmp::Reverse(relevance), "bob".to_string(), "bb".to_string())
        };
        // same relevance → alphabetical by display name
        assert!(key_a(100) < key_b(100));
        // higher relevance wins regardless of name
        assert!(key_b(200) < key_a(100));
    }

    #[test]
    fn relay_rank_scores_are_monotonically_decreasing() {
        assert!(wot_rank_score(0, false, 0) > wot_rank_score(1, false, 0));
        assert!(wot_rank_score(1, false, 0) > wot_rank_score(10, false, 0));
        assert!(wot_rank_score(0, true, 0) > wot_rank_score(0, false, 0));

        assert!(generic_relay_rank_score(0, false, 0) > generic_relay_rank_score(1, false, 0));
        assert!(generic_relay_rank_score(1, false, 0) > generic_relay_rank_score(10, false, 0));
    }

    #[test]
    fn nip05_strict_json_validates_64_hex_and_filters_relays_per_entry() {
        let keys = Keys::generate();
        let pk_hex = keys.public_key().to_hex();
        let json = format!(
            r#"{{
                "names": {{
                    "alice": "{pk_hex}",
                    "_": "{pk_hex}",
                    "bad_short": "deadbeef",
                    "bad_npub": "{}",
                    "bad_offcurve": "{}"
                }},
                "relays": {{
                    "{pk_hex}": [
                        "wss://relay.example.com",
                        "ws://insecure.example.com",
                        "https://not-a-relay.example.com",
                        "wss://127.0.0.1:7777",
                        "wss://localhost/relay",
                        "wss://user:pass@relay.example.com",
                        "wss://relay.two.example.org",
                        12345
                    ]
                }}
            }}"#,
            keys.public_key().to_bech32().unwrap(),
            "ff".repeat(32)
        );

        let (pk, relays) = parse_nip05_json_strict("alice", &json).unwrap();
        assert_eq!(pk, keys.public_key());
        assert_eq!(relays.len(), 2);
        assert_eq!(relays[0].as_str(), "wss://relay.example.com");
        assert_eq!(relays[1].as_str(), "wss://relay.two.example.org");

        // Root identifier `_` via `@domain`
        let (root_pk, _) = parse_nip05_json_strict("_", &json).unwrap();
        assert_eq!(root_pk, keys.public_key());
        assert_eq!(
            normalize_nip05_lookup_address("@example.com"),
            Some(("_".to_string(), "example.com".to_string(), "@example.com".to_string()))
        );

        // Invalid pubkeys strictly rejected
        assert!(parse_nip05_json_strict("bad_short", &json).is_err());
        assert!(parse_nip05_json_strict("bad_npub", &json).is_err());
        assert!(parse_nip05_json_strict("bad_offcurve", &json).is_err());
    }
}
