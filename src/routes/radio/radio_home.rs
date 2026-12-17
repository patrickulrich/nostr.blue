use crate::components::icons;
use crate::components::{RadioCard, RadioCardSkeleton};
use crate::hooks::use_infinite_scroll_with_generation;
use crate::hooks::use_stale_guard::{use_stale_guard, StaleGuard};
use crate::routes::Route;
use crate::stores::audio::radio_cache;
use crate::stores::{auth_store, nostr_client};
use crate::utils::radio::{
    fetch_featured_station_lists, fetch_radio_station_count, fetch_radio_stations,
    fetch_station_ranking_charts, fetch_stations_by_coordinates, search_radio_stations,
    FeaturedStationList, RadioStation as RadioStationData, ResolvedStationChart,
};
use dioxus::prelude::*;
use nostr::types::time::Timestamp;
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
    resolved.sort_by_key(|s| std::cmp::Reverse(s.created_at));
    resolved
}
/// Apply a completed page to the list signals: `has_more` policy, the
/// pagination cursor, and the station list itself. Callers additionally
/// store the page in the session cache.
fn apply_station_page(
    fetched: Vec<RadioStationData>,
    disable_pagination: bool,
    stations: &mut Signal<Vec<RadioStationData>>,
    oldest_timestamp: &mut Signal<Option<u64>>,
    has_more: &mut Signal<bool>,
) {
    if disable_pagination {
        // Favorites and NIP-50 search are single resolved views (search is
        // relevance-ordered, not `until`-chronological). Force `has_more` false
        // so the scroll sentinel never fires spurious `load_more` loops.
        has_more.set(false);
    } else {
        has_more.set(fetched.len() >= PAGE_SIZE);
    }
    let next_cursor = if disable_pagination {
        None
    } else {
        compute_next_until_cursor(&fetched, None, true)
    };
    oldest_timestamp.set(next_cursor);
    stations.set(fetched);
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
async fn run_radio_fetch(
    task: RadioFetchTask,
    mut stations: Signal<Vec<RadioStationData>>,
    mut is_loading: Signal<bool>,
    mut error: Signal<Option<String>>,
    mut oldest_timestamp: Signal<Option<u64>>,
    mut has_more: Signal<bool>,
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

    // DB-first instant paint (list modes, foreground only): station events
    // persist in the SDK database, so a warm app paints the newest page
    // immediately while the network fetch runs; the network result below
    // replaces it when it lands (unless the network returns an empty flake).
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
            apply_station_page(
                db_stations,
                false,
                &mut stations,
                &mut oldest_timestamp,
                &mut has_more,
            );
            is_loading.set(false);
        }
    }

    // The favorites coordinate set the resolved page is based on (cache
    // snapshot — keeps the entry consistent with what was rendered).
    let mut favorites_snapshot: Option<std::collections::HashSet<String>> = None;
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
        fetch_radio_stations(genre_filter.as_deref(), PAGE_SIZE, None).await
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
                is_loading.set(false);
                return;
            }
            apply_station_page(
                fetched_stations.clone(),
                disable_pagination,
                &mut stations,
                &mut oldest_timestamp,
                &mut has_more,
            );
            if !fetched_stations.is_empty() || in_favorites_mode || in_search_mode {
                radio_cache::store(&cache_key, fetched_stations, favorites_snapshot);
            }
        }
        Err(e) => {
            if background || painted_from_db {
                // Keep the cached/DB paint; the next effect run retries.
                log::warn!("Radio refresh failed (keeping painted list): {e}");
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
    let mut oldest_timestamp = use_signal(|| None::<u64>);
    let mut loading_more = use_signal(|| false);
    let mut load_more_failures = use_signal(|| 0u32);
    let feed_reset_generation = use_stale_guard();
    let mut selected_country = use_signal(String::new);
    let mut selected_language = use_signal(String::new);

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
            return;
        }
        let generation = fetch_gen.bump();
        let in_favorites_mode = !in_search_mode && genre.as_str() == FAVORITES_GENRE;
        let favorites_signer_ready = in_favorites_mode && *nostr_client::HAS_SIGNER.read();
        feed_reset_generation.bump();
        error.set(None);
        loading_more.set(false);
        load_more_failures.set(0);
        selected_country.set(String::new());
        selected_language.set(String::new());

        if in_favorites_mode && !favorites_signer_ready {
            is_loading.set(true);
            oldest_timestamp.set(None);
            has_more.set(false);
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
            apply_station_page(
                entry.stations.clone(),
                in_favorites_mode || in_search_mode,
                &mut stations,
                &mut oldest_timestamp,
                &mut has_more,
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
                    oldest_timestamp,
                    has_more,
                    fetch_gen,
                )
                .await;
            });
            return;
        }

        is_loading.set(true);
        oldest_timestamp.set(None);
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
                oldest_timestamp,
                has_more,
                fetch_gen,
            )
            .await;
        });
    });
    let load_more = move || {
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
        let until = match *oldest_timestamp.read() {
            Some(ts) => ts,
            None => return,
        };
        let generation = fetch_gen.current();
        loading_more.set(true);
        spawn(async move {
            let genre_filter = if genre.as_str() == "all" {
                None
            } else {
                Some(genre.clone())
            };
            let result = fetch_radio_stations(
                genre_filter.as_deref(),
                PAGE_SIZE,
                Some(Timestamp::from_secs(until)),
            )
            .await;
            if fetch_gen.current() != generation {
                return;
            }
            match result {
                Ok(mut new_stations) => {
                    let existing: std::collections::HashSet<String> =
                        stations.read().iter().map(|s| s.coordinate.clone()).collect();
                    let mut unique: Vec<RadioStationData> = new_stations
                        .iter()
                        .filter(|s| !existing.contains(&s.coordinate))
                        .cloned()
                        .collect();

                    // Bulk-migration collision guard: if a full page returned
                    // zero new stations at the same inclusive `until` second,
                    // step past that second once before concluding end-of-feed.
                    if unique.is_empty() && new_stations.len() >= PAGE_SIZE {
                        let next_ts = compute_next_until_cursor(&new_stations, Some(until), false);
                        if let Some(stepped_ts) = next_ts
                            && stepped_ts < until
                            && let Ok(stepped_page) = fetch_radio_stations(
                                genre_filter.as_deref(),
                                PAGE_SIZE,
                                Some(Timestamp::from_secs(stepped_ts)),
                            )
                            .await
                        {
                            if fetch_gen.current() != generation {
                                return;
                            }
                            unique = stepped_page
                                .iter()
                                .filter(|s| !existing.contains(&s.coordinate))
                                .cloned()
                                .collect();
                            new_stations = stepped_page;
                        }
                    }

                    if !new_stations.is_empty() {
                        let next_cursor = compute_next_until_cursor(
                            &new_stations,
                            Some(until),
                            !unique.is_empty(),
                        );
                        oldest_timestamp.set(next_cursor);
                    }
                    has_more.set(new_stations.len() >= PAGE_SIZE && !unique.is_empty());
                    if !unique.is_empty() {
                        let mut updated = stations.read().clone();
                        updated.extend(unique);
                        stations.set(updated);
                        let cache_key = radio_cache::genre_key(&genre);
                        radio_cache::append_page(&cache_key, &new_stations);
                    }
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
    let sentinel_id =
        use_infinite_scroll_with_generation(load_more, has_more, loading_more, feed_reset_generation);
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
        div { class: "min-h-screen",
            div { class: "sticky top-0 z-30 bg-background/80 backdrop-blur-sm border-b border-border",
                div { class: "px-4 py-3",
                    div { class: "flex items-center justify-between",
                        div { class: "flex items-center gap-3",
                            div { class: "w-10 h-10 rounded-full bg-red-500/10 flex items-center justify-center",
                                icons::RadioIcon { class: "w-5 h-5 text-red-500" }
                            }
                            div {
                                h1 { class: "text-xl font-bold", "Internet Radio" }
                                p { class: "text-xs text-muted-foreground",
                                    if let Some(count) = *total_station_count.read() {
                                        "{format_with_commas(count)} live stations on the Nostr network"
                                    } else {
                                        "Live streaming stations from the Nostr network"
                                    }
                                }
                            }
                        }
                        if is_logged_in {
                            Link {
                                to: Route::RadioStationNew { edit_naddr: None },
                                class: "flex items-center gap-2 px-4 py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition",
                                icons::PlusIcon { class: "w-4 h-4" }
                                "Add Station"
                            }
                        }
                    }
                }
                div { class: "px-4 py-2",
                    form { class: "flex gap-2", onsubmit: on_search_submit,
                        div { class: "relative flex-1",
                            input {
                                r#type: "text",
                                placeholder: "Search stations (NIP-50)...",
                                class: "w-full px-4 py-2 pl-10 bg-muted border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                                value: "{search_input}",
                                oninput: move |e| search_input.set(e.value()),
                            }
                            icons::SearchIcon { class: "w-4 h-4 absolute left-3 top-1/2 -translate-y-1/2 text-muted-foreground" }
                        }
                        if *is_searching.read() {
                            button {
                                r#type: "button",
                                class: "px-3 py-2 bg-muted hover:bg-muted/80 rounded-lg transition flex items-center gap-1",
                                onclick: clear_search,
                                icons::XIcon { class: "w-4 h-4" }
                                "Clear"
                            }
                        }
                    }
                }
                if *is_searching.read() {
                    div { class: "px-4 pb-3",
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
                    div { class: "px-4 pb-3 overflow-x-auto scrollbar-hide",
                        div { class: "flex gap-2",
                            button {
                                class: if *selected_genre.read() == FEATURED_TAB { "px-3 py-1.5 rounded-full text-sm font-medium bg-primary text-primary-foreground whitespace-nowrap transition" } else { "px-3 py-1.5 rounded-full text-sm font-medium bg-muted hover:bg-muted/80 whitespace-nowrap transition" },
                                onclick: move |_| selected_genre.set(FEATURED_TAB.to_string()),
                                "★ Featured"
                            }
                            if is_logged_in {
                                button {
                                    class: if *selected_genre.read() == FAVORITES_GENRE { "px-3 py-1.5 rounded-full text-sm font-medium bg-primary text-primary-foreground whitespace-nowrap transition" } else { "px-3 py-1.5 rounded-full text-sm font-medium bg-muted hover:bg-muted/80 whitespace-nowrap transition" },
                                    onclick: move |_| selected_genre.set(FAVORITES_GENRE.to_string()),
                                    "♥ Favorites"
                                }
                            }
                            for genre in GENRES.iter() {
                                button {
                                    key: "{genre}",
                                    class: if *selected_genre.read() == *genre { "px-3 py-1.5 rounded-full text-sm font-medium bg-primary text-primary-foreground whitespace-nowrap transition" } else { "px-3 py-1.5 rounded-full text-sm font-medium bg-muted hover:bg-muted/80 whitespace-nowrap transition" },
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
            div { class: "p-4",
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
                                    div { class: "grid grid-cols-2 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5 gap-4",
                                        for (station , _entry) in active_chart.stations.iter() {
                                            RadioCard {
                                                key: "chart-{active_chart.metric}-{station.coordinate}",
                                                station: station.clone(),
                                                compact: true,
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        for list in featured_lists.read().iter() {
                            div { key: "{list.coordinate}", class: "space-y-3",
                                div {
                                    h2 { class: "text-lg font-bold", "{list.name}" }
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
                                        }
                                    }
                                }
                            }
                        }
                    }
                } else if let Some(err) = error.read().as_ref() {
                    div { class: "flex flex-col items-center justify-center py-12 text-center",
                        div { class: "w-16 h-16 rounded-full bg-destructive/10 flex items-center justify-center mb-4",
                            span { class: "text-destructive text-2xl", "!" }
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
                                to: Route::RadioStationNew { edit_naddr: None },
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
                        let filtered_stations: Vec<RadioStationData> = all_loaded
                            .into_iter()
                            .filter(|s| {
                                (country_filter.is_empty()
                                    || s.country_code.as_deref() == Some(country_filter.as_str()))
                                    && (lang_filter.is_empty()
                                        || s.languages.iter().any(|l| l == &lang_filter))
                            })
                            .collect();
                        let has_filters = !country_filter.is_empty() || !lang_filter.is_empty();
                        rsx! {
                            div {
                                if !countries.is_empty() || !langs.is_empty() {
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
                                        if has_filters {
                                            button {
                                                r#type: "button",
                                                class: "px-2.5 py-1.5 text-xs text-muted-foreground hover:text-foreground transition",
                                                onclick: move |_| {
                                                    selected_country.set(String::new());
                                                    selected_language.set(String::new());
                                                },
                                                "Clear filters"
                                            }
                                        }
                                    }
                                }
                                if filtered_stations.is_empty() {
                                    div { class: "py-10 text-center text-sm text-muted-foreground",
                                        "No loaded stations match the selected country/language filter."
                                    }
                                } else {
                                    div { class: "grid grid-cols-2 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5 gap-4",
                                        for station in filtered_stations.iter() {
                                            RadioCard {
                                                key: "{station.coordinate}",
                                                station: station.clone(),
                                                compact: true,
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
