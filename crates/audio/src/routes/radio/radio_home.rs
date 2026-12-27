use nostrblue_protocol::CompactSortExt;
use crate::components::icons;
use crate::components::{PublishQueueIndicator, RadioCard, RadioCardSkeleton, WotTogglePill};
use crate::hooks::use_infinite_scroll_gated;
use crate::hooks::use_stale_guard::{use_stale_guard, StaleGuard};
use crate::routes::MobileMenuAvatarTrigger;
use crate::stores::audio::radio_cache;
use crate::stores::{auth_store, nostr_client};
use crate::utils::radio::{
    fetch_featured_station_lists, fetch_radio_station_count, fetch_radio_stations_page,
    fetch_station_ranking_charts, fetch_stations_by_coordinates, search_radio_stations,
    FeaturedStationList, RadioBrowseCursor, RadioStation as RadioStationData, ResolvedStationChart,
};
use dioxus::prelude::*;
use std::collections::HashSet;
/// Common radio genres for filtering
const GENRES: &[&str] = &[
    "all",
    "rock",
    "pop",
    "jazz",
    "electronic",
    "classical",
    "hip-hop",
    "country",
    "ambient",
    "metal",
    "folk",
    "indie",
    "blues",
    "reggae",
    "latin",
    "world",
    "news",
    "talk",
];
/// Number of stations fetched per page (initial load + each load_more batch).
const PAGE_SIZE: usize = 50;
/// Pseudo-genre selecting curated Featured collections + Signal Charts
const FEATURED_TAB: &str = "featured";
/// Pseudo-genre selecting the user's favorites list
const FAVORITES_GENRE: &str = "favorites";
/// Consecutive load_more failures before the sentinel is retired. One
/// transient relay timeout must leave pagination retryable; a genuinely
/// dead query must not re-fetch on every sentinel intersection forever.
const LOAD_MORE_MAX_CONSECUTIVE_FAILURES: u32 = 3;

/// Format an integer with thousands separators (e.g. `40258` → `"40,258"`).
fn format_with_commas(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (idx, ch) in digits.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

/// Compute the next inclusive `until` cursor for pagination while handling
/// bulk-migration timestamp collisions (many stations sharing one second).
///
/// - Normally returns `Some(min_ts)` (inclusive!) so stations sharing the
///   boundary second that didn't fit in this page are recovered on the next
///   page via coordinate deduplication instead of being skipped.
/// - When `prev_cursor == Some(min_ts)` AND the page yielded zero new unique
///   stations (all `PAGE_SIZE` items fell inside one second), advances to
///   `min_ts.saturating_sub(1)` so pagination makes forward progress and never
///   loops infinitely.
///
/// Pure; unit-testable without a relay or Dioxus runtime.
pub(crate) fn compute_next_until_cursor(
    page: &[RadioStationData],
    prev_cursor: Option<u64>,
    had_unique_items: bool,
) -> Option<u64> {
    let min_ts = page.iter().map(|s| s.created_at).min()?;
    if !had_unique_items && prev_cursor == Some(min_ts) {
        Some(min_ts.saturating_sub(1))
    } else {
        Some(min_ts)
    }
}
/// Parse a favorite station coordinate (`31237:pubkey:d`) into its parts.
/// Pure; testable without a Dioxus runtime.
fn parse_favorite_coordinate(coordinate: &str) -> Option<(String, String)> {
    let mut parts = coordinate.split(':');
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some("31237"), Some(pubkey), Some(d_tag), None) if !pubkey.is_empty() && !d_tag.is_empty() => {
            Some((pubkey.to_string(), d_tag.to_string()))
        }
        _ => None,
    }
}
/// Resolve one favorite coordinate from the local SDK database only
/// (instant — a favorited station was necessarily rendered before, so the
/// local copy almost always exists). Newest version wins (addressable
/// semantics).
async fn resolve_favorite_from_db(pubkey: &str, d_tag: &str) -> Option<RadioStationData> {
    let client = nostr_client::get_client()?;
    let pk = nostr::key::PublicKey::from_hex(pubkey).ok()?;
    let filter = nostr::filter::Filter::new()
        .kind(nostr::event::Kind::Custom(
            crate::utils::radio::KIND_RADIO_STATION,
        ))
        .author(pk)
        .identifier(d_tag.to_string())
        .limit(5);
    let db_events = client.database().query(filter).await.ok()?;
    let event = db_events.into_iter().max_by_key(|e| e.created_at)?;
    crate::utils::radio::RadioStation::from_event(&event).ok()
}
/// Resolve the favorites coordinate set to full stations: DB-first (each
/// coordinate is an instant local lookup), then ONE batched relay REQ for
/// whatever the DB misses — replacing the old per-coordinate network
/// ladders (up to 3×10s + sleeps each) with a single round trip.
/// Unresolvable coordinates are skipped so one dead station never blanks
/// the view.
async fn resolve_favorites(favorites: &std::collections::HashSet<String>) -> Vec<RadioStationData> {
    let mut by_coord: std::collections::HashMap<String, RadioStationData> =
        std::collections::HashMap::new();
    let mut missing: Vec<(String, String)> = Vec::new();
    for coordinate in favorites {
        let Some((pubkey, d_tag)) = parse_favorite_coordinate(coordinate) else {
            continue;
        };
        match resolve_favorite_from_db(&pubkey, &d_tag).await {
            Some(station) => {
                by_coord.insert(station.coordinate.clone(), station);
            }
            None => missing.push((pubkey, d_tag)),
        }
    }
    if !missing.is_empty() {
        match fetch_stations_by_coordinates(&missing, std::time::Duration::from_secs(8)).await {
            Ok(found) => {
                for station in found {
                    by_coord.insert(station.coordinate.clone(), station);
                }
            }
            Err(e) => log::warn!("Favorites batch resolve failed: {e}"),
        }
    }
    let mut resolved: Vec<RadioStationData> = by_coord.into_values().collect();
    resolved.sort_compact_by_key(|s| std::cmp::Reverse(s.created_at));
    resolved
}
/// Apply a completed browse/search/favorites page to the list signals.
#[allow(clippy::too_many_arguments)]
fn apply_station_page(
    fetched: Vec<RadioStationData>,
    disable_pagination: bool,
    cursor: Option<RadioBrowseCursor>,
    page_has_more: bool,
    stations: &mut Signal<Vec<RadioStationData>>,
    browse_cursor: &mut Signal<RadioBrowseCursor>,
    has_more: &mut Signal<bool>,
    scroll_ready: &mut Signal<bool>,
) {
    let effective_has_more = if disable_pagination {
        // Favorites and NIP-50 search are single resolved views (search is
        // relevance-ordered, not `until`-chronological). Force `has_more` false
        // so the scroll sentinel never fires spurious `load_more` loops.
        false
    } else {
        page_has_more
    };
    has_more.set(effective_has_more);
    if disable_pagination {
        browse_cursor.set(RadioBrowseCursor {
            radio_relay_until: None,
            radio_relay_exhausted: true,
            pool_until: None,
            pool_exhausted: true,
        });
    } else if let Some(cur) = cursor {
        browse_cursor.set(cur);
    } else {
        let oldest = compute_next_until_cursor(&fetched, None, true);
        browse_cursor.set(RadioBrowseCursor {
            radio_relay_until: oldest,
            radio_relay_exhausted: !effective_has_more,
            pool_until: oldest,
            pool_exhausted: !effective_has_more,
        });
    }
    let has_items = !fetched.is_empty();
    stations.set(fetched);
    scroll_ready.set(!disable_pagination && has_items);
}
/// Parameters for one asynchronous /radio list load.
struct RadioFetchTask {
    /// Generation guard (invalidates on effect re-run).
    generation: u64,
    /// Stale-while-revalidate refresh behind an already-painted cached
    /// page: no skeletons, and failures keep the cached paint.
    background: bool,
    in_search_mode: bool,
    in_favorites_mode: bool,
    genre: String,
    query: String,
    cache_key: String,
}
/// The shared fetch task used by both the cache-miss (skeleton) path and
/// the stale-while-revalidate background refresh.
#[allow(clippy::too_many_arguments)]
async fn run_radio_fetch(
    task: RadioFetchTask,
    mut stations: Signal<Vec<RadioStationData>>,
    mut is_loading: Signal<bool>,
    mut error: Signal<Option<String>>,
    mut browse_cursor: Signal<RadioBrowseCursor>,
    mut has_more: Signal<bool>,
    mut scroll_ready: Signal<bool>,
    fetch_gen: StaleGuard,
) {
    let RadioFetchTask {
        generation,
        background,
        in_search_mode,
        in_favorites_mode,
        genre,
        query,
        cache_key,
    } = task;

    // DB-first instant paint (list modes, foreground only): paint stations
    // immediately to avoid skeleton flash, but keep `scroll_ready = false` and
    // do not clobber `has_more` until the live network page returns its real
    // per-source `RadioBrowseCursor`.
    let mut painted_from_db = false;
    if !background && !in_search_mode && !in_favorites_mode {
        let genre_filter = if genre.as_str() == "all" {
            None
        } else {
            Some(genre.clone())
        };
        if let Some(db_stations) =
            crate::utils::radio::fetch_radio_stations_from_db(genre_filter.as_deref(), PAGE_SIZE)
                .await
            && fetch_gen.current() == generation
        {
            painted_from_db = !db_stations.is_empty();
            stations.set(db_stations);
            is_loading.set(false);
        }
    }

    // The favorites coordinate set the resolved page is based on (cache
    // snapshot — keeps the entry consistent with what was rendered).
    let mut favorites_snapshot: Option<std::collections::HashSet<String>> = None;
    let mut fetched_cursor: Option<RadioBrowseCursor> = None;
    let mut fetched_has_more = false;
    let result = if in_search_mode {
        search_radio_stations(&query, 100, None).await
    } else if in_favorites_mode {
        // `load()` coalesces concurrent callers, retries stale-client
        // races, and only fails when a fetch genuinely errored — "no
        // favorites yet" resolves as an empty Ok.
        match crate::stores::audio::radio_favorites::load().await {
            Err(err) => Err(err),
            Ok(()) => {
                let favorites = crate::stores::audio::radio_favorites::RADIO_FAVORITES
                    .read()
                    .favorites
                    .clone();
                favorites_snapshot = Some(favorites.clone());
                Ok(resolve_favorites(&favorites).await)
            }
        }
    } else {
        let genre_filter = if genre.as_str() == "all" {
            None
        } else {
            Some(genre.clone())
        };
        fetch_radio_stations_page(genre_filter.as_deref(), PAGE_SIZE, None, &HashSet::new())
            .await
            .map(|page| {
                fetched_has_more = page.has_more;
                fetched_cursor = Some(page.next_cursor);
                page.stations
            })
    };

    if fetch_gen.current() != generation {
        return;
    }
    let disable_pagination = in_favorites_mode || in_search_mode;
    match result {
        Ok(fetched_stations) => {
            if fetched_stations.is_empty() && (background || painted_from_db) {
                // Never wipe an already-painted cached or DB-first page with an
                // empty network flake, and do not cache `[]` for 2 minutes.
                log::debug!("Radio fetch returned empty; keeping painted list");
                if painted_from_db && !disable_pagination {
                    let current = stations.peek().clone();
                    let oldest = compute_next_until_cursor(&current, None, true);
                    browse_cursor.set(RadioBrowseCursor {
                        radio_relay_until: oldest,
                        radio_relay_exhausted: oldest.is_none(),
                        pool_until: oldest,
                        pool_exhausted: oldest.is_none(),
                    });
                    has_more.set(oldest.is_some());
                    scroll_ready.set(!current.is_empty());
                }
                is_loading.set(false);
                return;
            }

            // If this is a background stale-while-revalidate refresh on a list
            // that the user already paginated past page 1, prepend any brand-new
            // stations at the top without discarding loaded pages or resetting
            // the active pagination cursor.
            if background && !disable_pagination && stations.peek().len() > PAGE_SIZE {
                let mut current = stations.peek().clone();
                let existing: HashSet<String> =
                    current.iter().map(|s| s.coordinate.clone()).collect();
                let mut newer: Vec<RadioStationData> = fetched_stations
                    .into_iter()
                    .filter(|s| !existing.contains(&s.coordinate))
                    .collect();
                if !newer.is_empty() {
                    newer.extend(current);
                    current = newer;
                    stations.set(current.clone());
                    let cur = browse_cursor.peek().clone();
                    let hm = *has_more.peek();
                    radio_cache::store_with_cursor(&cache_key, current, None, Some(cur), hm);
                }
                is_loading.set(false);
                return;
            }

            apply_station_page(
                fetched_stations.clone(),
                disable_pagination,
                fetched_cursor.clone(),
                fetched_has_more,
                &mut stations,
                &mut browse_cursor,
                &mut has_more,
                &mut scroll_ready,
            );
            #[cfg(feature = "android_auto")]
            if !fetched_stations.is_empty() && !in_search_mode {
                let cache_auto_key = if in_favorites_mode {
                    Some("radio_favorites")
                } else if genre == FEATURED_TAB || genre == "all" {
                    Some("radio_featured")
                } else {
                    None
                };
                if let Some(auto_key) = cache_auto_key {
                    let auto_tracks: Vec<crate::stores::music_player::MusicTrack> = fetched_stations
                        .iter()
                        .take(50)
                        .cloned()
                        .map(crate::stores::music_player::MusicTrack::from)
                        .collect();
                    if let Ok(json) = serde_json::to_string(&auto_tracks) {
                        std::mem::drop(tokio::task::spawn_blocking(move || {
                            let _ = crate::platform::android_media::save_browse_cache(
                                auto_key, &json,
                            );
                        }));
                    }
                }
            }
            if !fetched_stations.is_empty() || in_favorites_mode || in_search_mode {
                if disable_pagination {
                    radio_cache::store(&cache_key, fetched_stations, favorites_snapshot);
                } else {
                    radio_cache::store_with_cursor(
                        &cache_key,
                        fetched_stations,
                        None,
                        fetched_cursor,
                        fetched_has_more,
                    );
                }
            }
        }
        Err(e) => {
            if background || painted_from_db {
                // Keep the cached/DB paint; enable pagination from oldest DB item if DB-painted.
                log::warn!("Radio refresh failed (keeping painted list): {e}");
                if painted_from_db && !disable_pagination {
                    let current = stations.peek().clone();
                    let oldest = compute_next_until_cursor(&current, None, true);
                    browse_cursor.set(RadioBrowseCursor {
                        radio_relay_until: oldest,
                        radio_relay_exhausted: oldest.is_none(),
                        pool_until: oldest,
                        pool_exhausted: oldest.is_none(),
                    });
                    has_more.set(oldest.is_some());
                    scroll_ready.set(!current.is_empty());
                }
                is_loading.set(false);
                return;
            }
            let message = if in_favorites_mode {
                log::warn!("Favorites load failed: {e}");
                "Couldn't load your favorites from relays — try again".to_string()
            } else {
                log::error!("Failed to fetch radio stations: {e}");
                e
            };
            error.set(Some(message));
            // The sentinel rests: there is no pagination to attempt
            // behind a failed load.
            has_more.set(false);
            scroll_ready.set(false);
        }
    }
    is_loading.set(false);
}
#[component]
pub fn RadioHome() -> Element {
    let mut selected_genre = use_signal(|| FEATURED_TAB.to_string());
    let mut stations = use_signal(Vec::<RadioStationData>::new);
    let mut is_loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let mut search_query = use_signal(String::new);
    let mut search_input = use_signal(String::new);
    let mut is_searching = use_signal(|| false);
    let mut refetch_trigger = use_signal(|| 0u32);
    let fetch_gen = use_stale_guard();
    let discovery_guard = use_stale_guard();
    let mut has_more = use_signal(|| true);
    let mut browse_cursor = use_signal(RadioBrowseCursor::default);
    let mut scroll_ready = use_signal(|| false);
    let mut loading_more = use_signal(|| false);
    let mut load_more_failures = use_signal(|| 0u32);
    let feed_reset_generation = use_stale_guard();
    let mut selected_country = use_signal(String::new);
    let mut selected_language = use_signal(String::new);
    let mut https_only = use_signal(|| false);
    let mut wot_only = use_signal(|| false);

    // Phase 3 discovery state (Featured Collections + Signal Charts + NIP-45 COUNT)
    let mut featured_lists = use_signal(Vec::<FeaturedStationList>::new);
    let mut ranking_charts = use_signal(Vec::<ResolvedStationChart>::new);
    let mut active_chart_idx = use_signal(|| 0usize);
    let mut discovery_loading = use_signal(|| false);
    let mut total_station_count = use_signal(|| {
        radio_cache::peek_total_station_count().map(|(count, _)| count)
    });

    let is_logged_in = auth_store::get_pubkey().is_some();

    // Lazy, detached favorites load once `HAS_SIGNER` attaches (replaces the old
    // eager login-warmup load and per-card `FavoriteHeart` spawn storm).
    use_effect(move || {
        let client_ready = *nostr_client::CLIENT_INITIALIZED.read();
        let has_signer = *nostr_client::HAS_SIGNER.read();
        if client_ready
            && has_signer
            && matches!(
                crate::stores::audio::radio_favorites::RADIO_FAVORITES
                    .peek()
                    .status,
                crate::stores::audio::radio_favorites::RadioFavoritesStatus::Idle
                    | crate::stores::audio::radio_favorites::RadioFavoritesStatus::Failed(_)
            )
        {
            crate::platform::spawn::spawn_forever_catch_unwind("radio_favorites_load", async {
                let _ = crate::stores::audio::radio_favorites::load().await;
            });
        }
    });

    // Live NIP-45 total station count (cached 10m in `radio_cache`).
    use_effect(move || {
        if !*nostr_client::CLIENT_INITIALIZED.read() || nostr_client::NOSTR_CLIENT.read().is_none()
        {
            return;
        }
        if let Some((cached, fresh)) = radio_cache::peek_total_station_count() {
            total_station_count.set(Some(cached));
            if fresh {
                return;
            }
        }
        spawn(async move {
            if let Ok(count) = fetch_radio_station_count().await
                && count > 0
            {
                radio_cache::store_total_station_count(count);
                total_station_count.set(Some(count));
            }
        });
    });

    // Load Phase 3 Featured Collections & Signal Charts when viewing Featured tab.
    use_effect(move || {
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        let _ = refetch_trigger.read();
        let genre = selected_genre.read().clone();
        let query = search_query.read().clone();
        if !client_initialized
            || nostr_client::NOSTR_CLIENT.read().is_none()
            || !query.is_empty()
            || genre.as_str() != FEATURED_TAB
        {
            return;
        }
        let stamp = discovery_guard.bump();
        let cached_lists = radio_cache::peek_featured_lists();
        let cached_charts = radio_cache::peek_ranking_charts();
        let mut lists_fresh = false;
        let mut charts_fresh = false;
        if let Some((lists, fresh)) = cached_lists {
            featured_lists.set(lists);
            lists_fresh = fresh;
        }
        if let Some((charts, fresh)) = cached_charts {
            ranking_charts.set(charts);
            charts_fresh = fresh;
        }
        if lists_fresh && charts_fresh {
            discovery_loading.set(false);
            if featured_lists.peek().is_empty() && ranking_charts.peek().is_empty() {
                selected_genre.set("all".to_string());
            }
            return;
        }
        let had_paint = !featured_lists.peek().is_empty() || !ranking_charts.peek().is_empty();
        if !had_paint {
            discovery_loading.set(true);
        }
        spawn(async move {
            let (charts_res, lists_res) = futures::future::join(
                fetch_station_ranking_charts(),
                fetch_featured_station_lists(),
            )
            .await;
            if discovery_guard.is_stale(stamp) {
                return;
            }
            if let Ok(charts) = charts_res
                && !charts.is_empty()
            {
                radio_cache::store_ranking_charts(charts.clone());
                ranking_charts.set(charts);
                active_chart_idx.set(0);
            }
            if let Ok(lists) = lists_res
                && !lists.is_empty()
            {
                radio_cache::store_featured_lists(lists.clone());
                featured_lists.set(lists);
            }
            discovery_loading.set(false);
            // Seamless fallback: if no curated collections or observer charts
            // exist (e.g. offline, blocked radio relay, or local E2E mock relay),
            // switch directly to the chronological "All" grid.
            if featured_lists.peek().is_empty() && ranking_charts.peek().is_empty() {
                selected_genre.set("all".to_string());
            }
        });
    });

    use_effect(move || {
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        let _ = refetch_trigger.read();
        let genre = selected_genre.read().clone();
        let query = search_query.read().clone();
        if !client_initialized {
            return;
        }
        // Re-run when the client is rebuilt (login/logout swap): reading
        // NOSTR_CLIENT subscribes this effect to the swap, so the page
        // re-fetches on the new client instead of showing an error from a
        // fetch that raced the old (shutdown) pool.
        if nostr_client::NOSTR_CLIENT.read().is_none() {
            return;
        }
        let in_search_mode = !query.is_empty();
        if !in_search_mode && genre.as_str() == FEATURED_TAB {
            // Featured tab is driven by the discovery effect above.
            is_loading.set(false);
            has_more.set(false);
            scroll_ready.set(false);
            return;
        }
        let generation = fetch_gen.bump();
        let in_favorites_mode = !in_search_mode && genre.as_str() == FAVORITES_GENRE;
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let is_read_only = matches!(
            auth_store::AUTH_STATE.read().login_method,
            Some(auth_store::LoginMethod::ReadOnly)
        );
        let favorites_ready =
            in_favorites_mode && (has_signer || (is_read_only && auth_store::get_pubkey().is_some()));
        feed_reset_generation.bump();
        error.set(None);
        loading_more.set(false);
        load_more_failures.set(0);
        scroll_ready.set(false);
        selected_country.set(String::new());
        selected_language.set(String::new());

        if in_favorites_mode && !favorites_ready {
            // Only show loading spinner while an authenticated signing session is still
            // attaching its signer; unauthenticated sessions stop immediately.
            is_loading.set(auth_store::is_authenticated() && !is_read_only);
            browse_cursor.set(RadioBrowseCursor::default());
            has_more.set(false);
            scroll_ready.set(false);
            return;
        }

        let cache_key = if in_search_mode {
            radio_cache::search_key(&query)
        } else if in_favorites_mode {
            radio_cache::FAVORITES_KEY.to_string()
        } else {
            radio_cache::genre_key(&genre)
        };
        let current_favorites = if in_favorites_mode {
            Some(crate::stores::audio::radio_favorites::favorites_snapshot())
        } else {
            None
        };
        if let Some(entry) = radio_cache::peek(&cache_key) {
            let usable = entry.usable_without_refresh(current_favorites.as_ref());
            let disable_pagination = in_favorites_mode || in_search_mode;
            apply_station_page(
                entry.stations.clone(),
                disable_pagination,
                entry.cursor.clone(),
                entry.has_more,
                &mut stations,
                &mut browse_cursor,
                &mut has_more,
                &mut scroll_ready,
            );
            is_loading.set(false);
            if usable {
                return;
            }
            let task = RadioFetchTask {
                generation,
                background: true,
                in_search_mode,
                in_favorites_mode,
                genre,
                query,
                cache_key,
            };
            spawn(async move {
                run_radio_fetch(
                    task,
                    stations,
                    is_loading,
                    error,
                    browse_cursor,
                    has_more,
                    scroll_ready,
                    fetch_gen,
                )
                .await;
            });
            return;
        }

        is_loading.set(true);
        browse_cursor.set(RadioBrowseCursor::default());
        has_more.set(!(in_favorites_mode || in_search_mode));
        let task = RadioFetchTask {
            generation,
            background: false,
            in_search_mode,
            in_favorites_mode,
            genre,
            query,
            cache_key,
        };
        spawn(async move {
            run_radio_fetch(
                task,
                stations,
                is_loading,
                error,
                browse_cursor,
                has_more,
                scroll_ready,
                fetch_gen,
            )
            .await;
        });
    });
    let trigger_load_more = move || {
        let mut loading_more = loading_more;
        let mut has_more = has_more;
        let mut browse_cursor = browse_cursor;
        let mut stations = stations;
        let mut load_more_failures = load_more_failures;
        if *loading_more.read() || !*has_more.read() {
            return;
        }
        let genre = selected_genre.read().clone();
        let query = search_query.read().clone();
        if !query.is_empty()
            || genre.as_str() == FAVORITES_GENRE
            || genre.as_str() == FEATURED_TAB
        {
            return;
        }
        let cur = browse_cursor.read().clone();
        if !cur.has_more() {
            has_more.set(false);
            return;
        }
        let generation = fetch_gen.current();
        let existing_coords: HashSet<String> = stations
            .peek()
            .iter()
            .map(|s| s.coordinate.clone())
            .collect();
        loading_more.set(true);
        spawn(async move {
            let genre_filter = if genre.as_str() == "all" {
                None
            } else {
                Some(genre.clone())
            };
            let result = fetch_radio_stations_page(
                genre_filter.as_deref(),
                PAGE_SIZE,
                Some(&cur),
                &existing_coords,
            )
            .await;
            if fetch_gen.current() != generation {
                return;
            }
            match result {
                Ok(page) => {
                    let current_existing: HashSet<String> = stations
                        .read()
                        .iter()
                        .map(|s| s.coordinate.clone())
                        .collect();
                    let unique: Vec<RadioStationData> = page
                        .stations
                        .iter()
                        .filter(|s| !current_existing.contains(&s.coordinate))
                        .cloned()
                        .collect();

                    browse_cursor.set(page.next_cursor.clone());
                    has_more.set(page.has_more);
                    if !unique.is_empty() {
                        let mut updated = stations.read().clone();
                        updated.extend(unique);
                        stations.set(updated);
                    }
                    let cache_key = radio_cache::genre_key(&genre);
                    radio_cache::append_page_with_cursor(
                        &cache_key,
                        &page.stations,
                        page.next_cursor,
                        page.has_more,
                    );
                    loading_more.set(false);
                    load_more_failures.set(0);
                }
                Err(e) => {
                    log::error!("Failed to load more radio stations: {}", e);
                    loading_more.set(false);
                    let failures = *load_more_failures.read() + 1;
                    load_more_failures.set(failures);
                    if failures >= LOAD_MORE_MAX_CONSECUTIVE_FAILURES {
                        has_more.set(false);
                    }
                }
            }
        });
    };
    let sentinel_id = use_infinite_scroll_gated(
        trigger_load_more,
        has_more,
        loading_more,
        scroll_ready,
        feed_reset_generation,
    );
    let on_search_submit = move |e: Event<FormData>| {
        e.prevent_default();
        let query = search_input.read().trim().to_string();
        if !query.is_empty() {
            is_searching.set(true);
            search_query.set(query);
        }
    };
    let clear_search = move |_| {
        search_input.set(String::new());
        search_query.set(String::new());
        is_searching.set(false);
    };
    rsx! {
        div { class: "min-h-dynamic-screen pb-mobile-shell sm:pb-safe-player",
            div { class: "sticky top-0 pt-safe-top lg:pt-0 z-30 nb-audio-header border-b border-border",
                div { class: "max-w-6xl mx-auto px-4 py-3 space-y-2.5",
                    div { class: "flex items-center justify-between gap-3",
                        div { class: "flex items-center gap-2.5 min-w-0",
                            div { class: "lg:hidden shrink-0",
                                MobileMenuAvatarTrigger {}
                            }
                            div { class: "w-10 h-10 rounded-full nb-orb-surface flex items-center justify-center shrink-0",
                                icons::RadioIcon { class: "w-5 h-5 text-red-500" }
                            }
                            div { class: "min-w-0",
                                h1 { class: "text-xl sm:text-2xl font-bold nb-font-editorial tracking-tight truncate",
                                    "Live Radio"
                                }
                                p { class: "text-xs text-muted-foreground truncate",
                                    if let Some(count) = *total_station_count.read() {
                                        "{format_with_commas(count)} live stations on Nostr"
                                    } else {
                                        "Live streaming stations across the Nostr network"
                                    }
                                }
                            }
                        }
                        div { class: "flex items-center gap-1.5 shrink-0",
                            Link {
                                to: crate::route_paths::music_home(),
                                class: "px-3 py-1.5 rounded-full text-xs font-medium bg-muted/80 text-muted-foreground hover:text-foreground hover:bg-accent transition inline-flex items-center gap-1.5",
                                icons::MusicIcon { class: "w-3.5 h-3.5 text-blue-500" }
                                span { class: "hidden sm:inline", "Music" }
                            }
                            PublishQueueIndicator {}
                        }
                    }
                    form { class: "flex gap-2", onsubmit: on_search_submit,
                        div { class: "relative flex-1",
                            input {
                                r#type: "text",
                                placeholder: "Search live radio stations...",
                                class: "w-full px-4 py-2 pl-9 pr-9 bg-muted/60 border border-border rounded-full text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                                value: "{search_input}",
                                oninput: move |e| search_input.set(e.value()),
                            }
                            icons::SearchIcon { class: "w-4 h-4 absolute left-3 top-1/2 -translate-y-1/2 text-muted-foreground pointer-events-none" }
                            if !search_input.read().is_empty() || *is_searching.read() {
                                button {
                                    r#type: "button",
                                    class: "absolute right-2.5 top-1/2 -translate-y-1/2 p-1 text-muted-foreground hover:text-foreground rounded-full transition",
                                    title: "Clear search",
                                    onclick: clear_search,
                                    icons::XMarkAlt3Icon { class: "w-3.5 h-3.5".to_string() }
                                }
                            }
                        }
                    }
                }
                if *is_searching.read() {
                    div { class: "max-w-6xl mx-auto px-4 pb-3",
                        div { class: "flex items-center gap-2 text-sm text-muted-foreground",
                            span { "Searching for: " }
                            span { class: "font-medium text-foreground", "{search_query}" }
                            if !*is_loading.read() {
                                {
                                    let count = stations.read().len();
                                    rsx! {
                                        span { class: "text-xs", "({count} results)" }
                                    }
                                }
                            }
                        }
                    }
                } else {
                    div { class: "max-w-6xl mx-auto px-4 pb-3 overflow-x-auto scrollbar-hide",
                        div { class: "flex gap-2",
                            button {
                                r#type: "button",
                                class: if *selected_genre.read() == FEATURED_TAB {
                                    "px-3.5 py-1.5 rounded-full text-xs font-semibold bg-blue-500 text-white whitespace-nowrap transition inline-flex items-center gap-1.5"
                                } else {
                                    "px-3.5 py-1.5 rounded-full text-xs font-medium bg-muted hover:bg-accent text-muted-foreground whitespace-nowrap transition inline-flex items-center gap-1.5"
                                },
                                onclick: move |_| selected_genre.set(FEATURED_TAB.to_string()),
                                icons::StarIcon { class: "w-3.5 h-3.5" }
                                "Featured"
                            }
                            if is_logged_in {
                                button {
                                    r#type: "button",
                                    class: if *selected_genre.read() == FAVORITES_GENRE {
                                        "px-3.5 py-1.5 rounded-full text-xs font-semibold bg-blue-500 text-white whitespace-nowrap transition inline-flex items-center gap-1.5"
                                    } else {
                                        "px-3.5 py-1.5 rounded-full text-xs font-medium bg-muted hover:bg-accent text-muted-foreground whitespace-nowrap transition inline-flex items-center gap-1.5"
                                    },
                                    onclick: move |_| selected_genre.set(FAVORITES_GENRE.to_string()),
                                    icons::HeartIcon { class: "w-3.5 h-3.5", filled: *selected_genre.read() == FAVORITES_GENRE }
                                    "Favorites"
                                }
                            }
                            for genre in GENRES.iter() {
                                button {
                                    key: "{genre}",
                                    r#type: "button",
                                    class: if *selected_genre.read() == *genre {
                                        "px-3.5 py-1.5 rounded-full text-xs font-semibold bg-blue-500 text-white whitespace-nowrap transition capitalize"
                                    } else {
                                        "px-3.5 py-1.5 rounded-full text-xs font-medium bg-muted hover:bg-accent text-muted-foreground whitespace-nowrap transition capitalize"
                                    },
                                    onclick: {
                                        let g = genre.to_string();
                                        move |_| selected_genre.set(g.clone())
                                    },
                                    "{genre}"
                                }
                            }
                        }
                    }
                }
            }
            div { class: "max-w-6xl mx-auto p-4",
                if !*nostr_client::CLIENT_INITIALIZED.read()
                    || (!*is_searching.read()
                        && *selected_genre.read() == FEATURED_TAB
                        && *discovery_loading.read())
                    || ((*is_searching.read() || *selected_genre.read() != FEATURED_TAB)
                        && *is_loading.read())
                {
                    div { class: "grid grid-cols-2 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5 gap-4",
                        for _ in 0..10 {
                            RadioCardSkeleton {}
                        }
                    }
                } else if !*is_searching.read() && *selected_genre.read() == FEATURED_TAB {
                    div { class: "space-y-8",
                        if !ranking_charts.read().is_empty() {
                            div { class: "space-y-4",
                                div { class: "flex flex-wrap items-center justify-between gap-2",
                                    h2 { class: "text-lg font-bold", "Live Charts" }
                                    div { class: "flex flex-wrap gap-2",
                                        for (idx , chart) in ranking_charts.read().iter().enumerate() {
                                            button {
                                                key: "{chart.metric}:{chart.window}",
                                                class: if *active_chart_idx.read() == idx {
                                                    "px-3 py-1 rounded-full text-xs font-medium bg-primary text-primary-foreground transition"
                                                } else {
                                                    "px-3 py-1 rounded-full text-xs font-medium bg-muted hover:bg-muted/80 transition"
                                                },
                                                onclick: move |_| active_chart_idx.set(idx),
                                                "{chart.title}"
                                            }
                                        }
                                    }
                                }
                                if let Some(active_chart) = ranking_charts.read().get(*active_chart_idx.read()) {
                                    {
                                        let chart_queue = std::sync::Arc::new(
                                            active_chart.stations.iter().map(|(s, _)| s.clone()).collect::<Vec<_>>()
                                        );
                                        rsx! {
                                            div { class: "grid grid-cols-2 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5 gap-4",
                                                for (idx , (station , entry)) in active_chart.stations.iter().enumerate() {
                                                    {
                                                        let live_label = match (&entry.artist, &entry.title) {
                                                            (Some(a), Some(t)) if !a.is_empty() && !t.is_empty() => Some(format!("{a} — {t}")),
                                                            (_, Some(t)) if !t.is_empty() => Some(t.clone()),
                                                            _ => entry.label.clone().filter(|l| !l.is_empty()),
                                                        };
                                                        rsx! {
                                                            RadioCard {
                                                                key: "chart-{active_chart.metric}-{station.coordinate}",
                                                                station: station.clone(),
                                                                compact: true,
                                                                queue: Some(chart_queue.clone()),
                                                                rank: Some((idx + 1) as u32),
                                                                live_track_label: live_label,
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        for list in featured_lists.read().iter() {
                            {
                                let list_queue = std::sync::Arc::new(list.stations.clone());
                                rsx! {
                                    div { key: "{list.coordinate}", class: "space-y-3",
                                        div {
                                            h2 { class: "text-lg font-bold nb-font-editorial", "{list.name}" }
                                            if let Some(ref desc) = list.description
                                                && !desc.trim().is_empty()
                                            {
                                                p { class: "text-xs text-muted-foreground", "{desc}" }
                                            }
                                        }
                                        div { class: "grid grid-cols-2 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5 gap-4",
                                            for station in list.stations.iter() {
                                                RadioCard {
                                                    key: "featured-{list.d_tag}-{station.coordinate}",
                                                    station: station.clone(),
                                                    compact: true,
                                                    queue: Some(list_queue.clone()),
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                } else if let Some(err) = error.read().as_ref() {
                    div { class: "flex flex-col items-center justify-center py-12 text-center",
                        div { class: "w-16 h-16 rounded-full bg-destructive/10 flex items-center justify-center mb-4",
                            icons::AlertTriangleIcon { class: "w-7 h-7 text-destructive" }
                        }
                        p { class: "text-lg font-medium text-destructive", "Failed to load stations" }
                        p { class: "text-sm text-muted-foreground mt-1", "{err}" }
                        button {
                            class: "mt-4 px-4 py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition",
                            onclick: move |_| {
                                refetch_trigger.set(refetch_trigger() + 1);
                            },
                            "Try Again"
                        }
                    }
                } else if stations.read().is_empty() {
                    div { class: "flex flex-col items-center justify-center py-12 text-center",
                        div { class: "w-16 h-16 rounded-full bg-muted flex items-center justify-center mb-4",
                            icons::RadioIcon { class: "w-5 h-5 text-muted-foreground" }
                        }
                        p { class: "text-lg font-medium", "No stations found" }
                        p { class: "text-sm text-muted-foreground mt-1",
                            if *is_searching.read() {
                                "No stations matched your search. Try a different name, genre, or country."
                            } else if *selected_genre.read() == FAVORITES_GENRE {
                                "No favorites yet. Tap the heart on a station to save it here!"
                            } else if *selected_genre.read() == "all" {
                                "Be the first to add a radio station!"
                            } else {
                                "No stations found for this genre. Try another genre or add one!"
                            }
                        }
                        if is_logged_in {
                            Link {
                                to: crate::route_paths::radio_station_new(None),
                                class: "mt-4 px-4 py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition",
                                "Add a Station"
                            }
                        }
                    }
                } else {
                    {
                        let all_loaded = stations.read().clone();
                        let mut countries: Vec<String> = all_loaded
                            .iter()
                            .filter_map(|s| s.country_code.clone())
                            .collect::<std::collections::BTreeSet<_>>()
                            .into_iter()
                            .collect();
                        countries.sort();
                        let mut langs: Vec<String> = all_loaded
                            .iter()
                            .flat_map(|s| s.languages.iter().cloned())
                            .collect::<std::collections::BTreeSet<_>>()
                            .into_iter()
                            .collect();
                        langs.sort();
                        let country_filter = selected_country.read().clone();
                        let lang_filter = selected_language.read().clone();
                        let require_https = *https_only.read();
                        let _wot_v = *crate::stores::social::wot_store::WOT_VERSION.read();
                        let wot_active = crate::stores::social::wot_store::is_wot_active();
                        let wot_filter = wot_active && *wot_only.read();
                        let filtered_stations: Vec<RadioStationData> = all_loaded
                            .into_iter()
                            .filter(|s| {
                                (country_filter.is_empty()
                                    || s.country_code.as_deref() == Some(country_filter.as_str()))
                                    && (lang_filter.is_empty()
                                        || s.languages.iter().any(|l| l == &lang_filter))
                                    && (!require_https
                                        || s.streams.iter().any(|st| st.url.starts_with("https://")))
                                    && (!wot_filter
                                        || crate::stores::social::wot_store::is_known_or_trusted(&s.pubkey))
                            })
                            .collect();
                        let browse_queue = std::sync::Arc::new(filtered_stations.clone());
                        let has_filters = !country_filter.is_empty() || !lang_filter.is_empty() || require_https || wot_filter;
                        let fav_lists = if *selected_genre.read() == FAVORITES_GENRE {
                            crate::stores::audio::radio_favorites::RADIO_FAVORITES.read().lists.clone()
                        } else {
                            Vec::new()
                        };
                        let active_fav_coord = crate::stores::audio::radio_favorites::RADIO_FAVORITES
                            .read()
                            .list_coordinate
                            .clone();
                        rsx! {
                            div {
                                if fav_lists.len() > 1 {
                                    div { class: "flex flex-wrap items-center gap-2 mb-4",
                                        span { class: "text-xs text-muted-foreground font-medium", "Active heart list:" }
                                        for list in fav_lists.iter() {
                                            {
                                                let coord = list.coordinate.clone();
                                                let active = active_fav_coord.as_deref() == Some(coord.as_str());
                                                rsx! {
                                                    button {
                                                        key: "{coord}",
                                                        r#type: "button",
                                                        class: if active {
                                                            "px-3 py-1 rounded-full text-xs font-semibold bg-blue-500/15 text-blue-600 dark:text-blue-400 border border-blue-500/30 transition"
                                                        } else {
                                                            "px-3 py-1 rounded-full text-xs font-medium bg-muted text-muted-foreground hover:text-foreground transition"
                                                        },
                                                        onclick: move |_| {
                                                            crate::stores::audio::radio_favorites::set_active_list(&coord);
                                                        },
                                                        "{list.name} ({list.stations.len()})"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                                div { class: "flex flex-wrap items-center gap-2 mb-4",
                                    if !countries.is_empty() {
                                        select {
                                            class: "px-2.5 py-1.5 bg-muted border border-border rounded-lg text-xs focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                                            value: "{country_filter}",
                                            onchange: move |e| selected_country.set(e.value()),
                                            option { value: "", "All Countries" }
                                            for cc in countries.iter() {
                                                option { key: "cc-{cc}", value: "{cc}", "{cc}" }
                                            }
                                        }
                                    }
                                    if !langs.is_empty() {
                                        select {
                                            class: "px-2.5 py-1.5 bg-muted border border-border rounded-lg text-xs focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                                            value: "{lang_filter}",
                                            onchange: move |e| selected_language.set(e.value()),
                                            option { value: "", "All Languages" }
                                            for lang in langs.iter() {
                                                option { key: "lang-{lang}", value: "{lang}", "{lang}" }
                                            }
                                        }
                                    }
                                    button {
                                        r#type: "button",
                                        class: if require_https {
                                            "px-3 py-1.5 rounded-lg text-xs font-medium bg-blue-500/15 text-blue-600 dark:text-blue-400 border border-blue-500/30 transition"
                                        } else {
                                            "px-3 py-1.5 rounded-lg text-xs font-medium bg-muted text-muted-foreground hover:text-foreground transition"
                                        },
                                        onclick: move |_| https_only.toggle(),
                                        "HTTPS only"
                                    }
                                    if wot_active {
                                        WotTogglePill {
                                            active: *wot_only.read(),
                                            compact: true,
                                            on_toggle: move |_| wot_only.toggle(),
                                        }
                                    }
                                    if has_filters {
                                        button {
                                            r#type: "button",
                                            class: "px-2.5 py-1.5 text-xs text-muted-foreground hover:text-foreground transition",
                                            onclick: move |_| {
                                                selected_country.set(String::new());
                                                selected_language.set(String::new());
                                                https_only.set(false);
                                                wot_only.set(false);
                                            },
                                            "Clear filters"
                                        }
                                    }
                                }
                                if filtered_stations.is_empty() {
                                    div { class: "py-10 text-center space-y-3",
                                        p { class: "text-sm text-muted-foreground",
                                            if wot_filter {
                                                "No loaded stations from your Web of Trust match the selected filters."
                                            } else {
                                                "No loaded stations match the selected filters."
                                            }
                                        }
                                        if wot_filter {
                                            button {
                                                r#type: "button",
                                                class: "px-4 py-1.5 rounded-full text-xs font-medium bg-primary text-primary-foreground hover:bg-primary/90 transition",
                                                onclick: move |_| wot_only.set(false),
                                                "Show all stations"
                                            }
                                        }
                                    }
                                } else {
                                    div { class: "grid grid-cols-2 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5 gap-4",
                                        for station in filtered_stations.iter() {
                                            RadioCard {
                                                key: "{station.coordinate}",
                                                station: station.clone(),
                                                compact: true,
                                                queue: Some(browse_queue.clone()),
                                            }
                                        }
                                    }
                                }
                                div {
                                    id: "{sentinel_id}",
                                    class: "p-8 flex justify-center",
                                    if *loading_more.read() {
                                        span { class: "animate-pulse text-muted-foreground text-sm",
                                            "Loading more stations..."
                                        }
                                    } else if *has_more.read() && *scroll_ready.read() {
                                        button {
                                            r#type: "button",
                                            class: "px-4 py-2 rounded-full text-xs font-medium border border-border bg-card hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                                            onclick: move |_| trigger_load_more(),
                                            "Load more stations"
                                        }
                                    } else if *load_more_failures.read() > 0 {
                                        button {
                                            r#type: "button",
                                            class: "px-4 py-2 rounded-full text-xs font-medium border border-border bg-card hover:bg-accent text-foreground transition cursor-pointer",
                                            onclick: move |_| {
                                                load_more_failures.set(0);
                                                has_more.set(true);
                                                trigger_load_more();
                                            },
                                            "Retry loading more stations"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_favorite_coordinate() {
        let pubkey = "79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798";
        assert_eq!(
            parse_favorite_coordinate(&format!("31237:{pubkey}:my-station")),
            Some((pubkey.to_string(), "my-station".to_string()))
        );
        // wrong kind
        assert_eq!(parse_favorite_coordinate(&format!("30078:{pubkey}:x")), None);
        // too many parts
        assert_eq!(
            parse_favorite_coordinate(&format!("31237:{pubkey}:x:y")),
            None
        );
        // empty pieces
        assert_eq!(parse_favorite_coordinate("31237::x"), None);
        assert_eq!(parse_favorite_coordinate("31237:abc:"), None);
        // garbage
        assert_eq!(parse_favorite_coordinate("naddr1xyz"), None);
    }

    #[test]
    fn test_format_with_commas() {
        assert_eq!(format_with_commas(0), "0");
        assert_eq!(format_with_commas(999), "999");
        assert_eq!(format_with_commas(1_000), "1,000");
        assert_eq!(format_with_commas(40_258), "40,258");
        assert_eq!(format_with_commas(1_234_567), "1,234,567");
    }

    #[test]
    fn test_compute_next_until_cursor_handles_timestamp_collisions() {
        let make_station = |d: &str, ts: u64| RadioStationData {
            event_id: format!("ev-{d}"),
            pubkey: "aa".repeat(32),
            d_tag: d.to_string(),
            coordinate: format!("31237:{}:{d}", "aa".repeat(32)),
            naddr: None,
            name: d.to_string(),
            description: None,
            thumbnail: None,
            website: None,
            location: None,
            country_code: None,
            genres: Vec::new(),
            languages: Vec::new(),
            streams: Vec::new(),
            created_at: ts,
        };
        // Normal page uses inclusive min_ts so colliding boundary stations are not skipped.
        let page = vec![make_station("a", 200), make_station("b", 100)];
        assert_eq!(compute_next_until_cursor(&page, None, true), Some(100));
        assert_eq!(compute_next_until_cursor(&page, Some(200), true), Some(100));
        // If every item on the page fell at `prev_cursor` with zero new unique items,
        // advance strictly past that second to avoid an infinite loop.
        let colliding = vec![make_station("c", 100), make_station("d", 100)];
        assert_eq!(
            compute_next_until_cursor(&colliding, Some(100), false),
            Some(99)
        );
        // Empty page produces None.
        assert_eq!(compute_next_until_cursor(&[], Some(100), false), None);
    }
}
