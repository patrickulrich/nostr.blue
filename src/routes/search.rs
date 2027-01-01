use crate::components::icons::{
    AlertTriangleIcon, BookmarkIcon, CheckIcon, ChevronDownIcon, ClockIcon, EditIcon, FilterIcon,
    RefreshIcon, SearchIcon, ShieldIcon, StarFilledIcon, StarIcon, TrashIcon, UserIcon, XIcon,
};
use crate::components::video_card::VideoCardSkeleton;
use crate::components::wot::wot_author_tier;
use crate::components::{
    Nip05Badge, NoteCard, NoteCardSkeleton, NoteFollowReportBanner, PhotoCard, PhotoCardSkeleton,
    PopoverBackdrop, PublishQueueIndicator, UserAvatar, VideoCard, WotAuthorCue, WotTogglePill,
};
use crate::hooks::use_viewport_engagement::{
    spawn_coalesced_count_flush, use_viewport_engagement_observer,
};
use crate::hooks::{
    use_mute_block_cache, use_stale_guard, use_windowed_list_scoped, WindowConfig,
};
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::routes::Route;
use crate::services::content_search::{
    get_contact_pubkeys, search_content_streaming_with_options, ContentSearchOptions,
    ContentSearchResult, ERR_SEARCH_RELAYS_UNREACHABLE,
};
use crate::services::profile_search::{
    resolve_nip05_profile, search_cached_profiles, search_profiles, ProfileSearchResult,
};
use crate::services::search::brainstorm_observer::{self, ObserverMode};
use crate::services::search::query_parser::{self, RemovableQueryChip, WotSort};
use crate::stores::profiles::get_cached_profile;
use crate::stores::social::wot_store;
use crate::stores::ui::settings_store::{
    self, AppSettingsStoreExt, SavedSearchPref, SETTINGS,
};
use crate::stores::ui::{search_history, search_results_cache};
use crate::stores::{auth_store, nostr_client, relay};
use dioxus::prelude::*;
use nostr_sdk::prelude::*;
use nostrblue_protocol::CompactSortExt;
use std::collections::HashSet;

#[derive(Clone, Copy, PartialEq, Debug)]
enum SearchTab {
    TextNotes,
    Articles,
    Events,
    Photos,
    Videos,
    People,
}

impl SearchTab {
    fn label(&self) -> &'static str {
        match self {
            SearchTab::TextNotes => "Posts",
            SearchTab::Articles => "Articles",
            SearchTab::Events => "Events",
            SearchTab::Photos => "Photos",
            SearchTab::Videos => "Videos",
            SearchTab::People => "People",
        }
    }

    fn cache_key(&self) -> &'static str {
        match self {
            SearchTab::TextNotes => "posts",
            SearchTab::Articles => "articles",
            SearchTab::Events => "events",
            SearchTab::Photos => "photos",
            SearchTab::Videos => "videos",
            SearchTab::People => "people",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum SortOrder {
    WebOfTrust,
    FollowingFirst,
    Newest,
    Oldest,
}

impl SortOrder {
    fn label(&self) -> &'static str {
        match self {
            SortOrder::WebOfTrust => "Web of Trust",
            SortOrder::FollowingFirst => "Following first",
            SortOrder::Newest => "Newest",
            SortOrder::Oldest => "Oldest",
        }
    }

    fn wot_sort(&self) -> WotSort {
        match self {
            SortOrder::Newest => WotSort::Recent,
            _ => WotSort::Rank,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum DateRangePreset {
    Last24h,
    Last7d,
    Last30d,
    AllTime,
}

impl DateRangePreset {
    fn label(self) -> &'static str {
        match self {
            Self::Last24h => "24h",
            Self::Last7d => "7d",
            Self::Last30d => "30d",
            Self::AllTime => "All time",
        }
    }

    fn since_value(self) -> Option<&'static str> {
        match self {
            Self::Last24h => Some("24h"),
            Self::Last7d => Some("7d"),
            Self::Last30d => Some("30d"),
            Self::AllTime => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum AuthorFilterMode {
    From,
    To,
}

/// Result page size; "Load more" raises the limit in these steps.
const BASE_LIMIT: usize = 50;
const MAX_LIMIT: usize = 150;
/// Debounce delay for free-text and NIP-05 queries (NIP-19 / 64-hex / URL-embedded NIP-19 resolve at 0ms).
const FREE_TEXT_DEBOUNCE_MS: u32 = 350;

#[component]
pub fn Search(q: String) -> Element {
    let mut active_tab = use_signal(|| SearchTab::TextNotes);
    let mut results = use_signal(Vec::<ContentSearchResult>::new);
    let mut profile_results = use_signal(Vec::<ProfileSearchResult>::new);
    let mut loading = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let mut search_relays_unreachable = use_signal(|| false);
    let mut contact_pubkeys = use_signal(Vec::<PublicKey>::new);

    let mut prev_route_q = use_signal(|| q.clone());
    // Committed query driving search execution.
    let mut query = use_signal(|| q.trim().to_string());
    // Live text in the search input.
    let mut draft_query = use_signal(|| q.clone());
    // Query corresponding to the currently loaded results (prevents stale mismatch).
    let mut searched_query = use_signal(String::new);

    let mut current_limit = use_signal(|| BASE_LIMIT);
    let mut sort_order = use_signal(|| SortOrder::WebOfTrust);
    let mut include_spam = use_signal(|| false);
    let mut wot_only = use_signal(|| false);
    let mut show_sort_dropdown = use_signal(|| false);
    let mut show_author_picker = use_signal(|| false);
    let mut author_filter_mode = use_signal(|| AuthorFilterMode::From);
    let mut author_picker_input = use_signal(String::new);
    let mut show_saved_popover = use_signal(|| false);
    let mut renaming_saved_idx = use_signal(|| None::<usize>);
    let mut rename_saved_draft = use_signal(String::new);

    let mut nip05_direct_hit = use_signal(|| None::<ProfileSearchResult>);
    let mut nip05_resolving = use_signal(|| false);

    let observer_mode = use_signal(brainstorm_observer::current_observer_cached);
    let mut dismiss_pov_hint = use_signal(|| false);
    let mut observer_refresh_tick = use_signal(|| 0u64);

    let mut search_task: Signal<Option<dioxus::core::Task>> = use_signal(|| None);
    let mut debounce_task: Signal<Option<dioxus::core::Task>> = use_signal(|| None);
    let stale_guard = use_stale_guard();
    let nip05_guard = use_stale_guard();
    let (cached_muted_posts, cached_blocked_users, cached_muted_words) = use_mute_block_cache();
    let nav = navigator();

    let search_list_id = use_hook(|| format!("nb-search-list-{}", uuid::Uuid::new_v4()));
    let pending_count_flush = use_signal(Vec::<EventId>::new);
    let count_flush_nonce = use_stale_guard();
    let engagement_observer = use_viewport_engagement_observer(
        Some(search_list_id.clone()),
        pending_count_flush,
        count_flush_nonce,
    );
    use_effect(move || {
        let nonce = count_flush_nonce.track();
        spawn_coalesced_count_flush(nonce, count_flush_nonce, pending_count_flush, 20);
    });

    let detected_type = use_memo(move || query_parser::detect_search_type(&draft_query.read()));
    let unknown_authors = use_memo(move || {
        if let query_parser::SearchType::FullText(parsed) = &*detected_type.read() {
            let (_, unresolved) =
                crate::services::content_search::resolve_author_names(&parsed.author_names);
            unresolved
        } else {
            Vec::new()
        }
    });
    let active_chips = use_memo(move || {
        let raw = draft_query.read().clone();
        let unknown = unknown_authors.read().clone();
        query_parser::extract_removable_chips(&raw, &unknown)
    });

    let author_picker_candidates = use_memo(move || {
        let filter_text = author_picker_input.read().trim().to_string();
        let contacts = contact_pubkeys.read().clone();
        if !filter_text.is_empty() {
            return search_cached_profiles(&filter_text, 8, &contacts, &[]);
        }
        let mut out = Vec::new();
        for pk in contacts.iter().take(12) {
            let hex = pk.to_hex();
            let cached = get_cached_profile(&hex);
            out.push(ProfileSearchResult {
                pubkey: *pk,
                name: cached.as_ref().and_then(|p| p.name.clone()),
                display_name: cached.as_ref().and_then(|p| p.display_name.clone()),
                picture: cached.as_ref().and_then(|p| p.picture.clone()),
                nip05: cached.as_ref().and_then(|p| p.nip05.clone()),
                is_contact: true,
                is_thread_participant: false,
                relevance: 1000,
            });
            if out.len() >= 8 {
                break;
            }
        }
        out
    });

    use_effect(use_reactive!(|q| {
        if *prev_route_q.peek() == q {
            return;
        }
        prev_route_q.set(q.clone());
        if let Some(task) = debounce_task.write().take() {
            task.cancel();
        }
        let trimmed = q.trim().to_string();
        draft_query.set(q);
        query.set(trimmed.clone());
        current_limit.set(BASE_LIMIT);
        if trimmed.is_empty() {
            searched_query.set(String::new());
            results.set(Vec::new());
            profile_results.set(Vec::new());
            nip05_direct_hit.set(None);
        }
    }));

    // NIP-19 / 64-hex / URL-embedded NIP-19 lookups route straight to their
    // viewers (0ms instant resolution via split debounce) instead of full-text search.
    {
        let query_for_redirect = query;
        let mut last_redirected = use_signal(String::new);
        use_effect(move || {
            let q = query_for_redirect.read().clone();
            if q.is_empty() || *last_redirected.read() == q {
                return;
            }
            let navigator = navigator();
            match query_parser::detect_search_type(&q) {
                query_parser::SearchType::ProfileLookup { pubkey, .. } => {
                    last_redirected.set(q.clone());
                    navigator.push(Route::AddressViewer {
                        address: crate::utils::nips::nip19_urls::profile_route_id(&pubkey.to_hex()),
                    });
                }
                query_parser::SearchType::NoteLookup {
                    event_id, author, ..
                } => {
                    last_redirected.set(q.clone());
                    navigator.push(Route::Note {
                        note_id: crate::utils::nips::nip19_urls::note_route_id(
                            &event_id.to_hex(),
                            author.map(|pk| pk.to_hex()).as_deref(),
                        ),
                        from_voice: None,
                    });
                }
                query_parser::SearchType::AddressLookup { .. } => {
                    last_redirected.set(q.clone());
                    let clean_identifier =
                        query_parser::extract_nip19_bech32(&q).unwrap_or(q);
                    navigator.push(Route::Nip19Handler {
                        identifier: clean_identifier,
                    });
                }
                query_parser::SearchType::HexLookup { event_id, pubkey } => {
                    last_redirected.set(q.clone());
                    let id_hex = event_id.to_hex();
                    let nav = navigator;
                    spawn(async move {
                        let event_found = matches!(
                            nostr_client::fetch_event_by_id(
                                &id_hex,
                                nostr_client::FetchProfile::Fast,
                            )
                            .await,
                            Ok(Some(_))
                        );
                        if event_found {
                            nav.push(Route::Note {
                                note_id: crate::utils::nips::nip19_urls::note_route_id(
                                    &id_hex, None,
                                ),
                                from_voice: None,
                            });
                        } else if let Some(pk) = pubkey {
                            nav.push(Route::AddressViewer {
                                address: crate::utils::nips::nip19_urls::profile_route_id(
                                    &pk.to_hex(),
                                ),
                            });
                        } else {
                            nav.push(Route::Note {
                                note_id: crate::utils::nips::nip19_urls::note_route_id(
                                    &id_hex, None,
                                ),
                                from_voice: None,
                            });
                        }
                    });
                }
                _ => {}
            }
        });
    }

    // Direct NIP-05 lookup effect (`user@domain.tld` or `@domain.tld`).
    use_effect(move || {
        let q = query.read().clone();
        let req = nip05_guard.bump();
        if let query_parser::SearchType::Nip05Lookup { address, .. } =
            query_parser::detect_search_type(&q)
        {
            nip05_direct_hit.set(None);
            nip05_resolving.set(true);
            let contacts = contact_pubkeys.peek().clone();
            spawn(async move {
                let resolved = resolve_nip05_profile(&address).await;
                if nip05_guard.is_stale(req) {
                    return;
                }
                match resolved {
                    Ok(Some(res)) => {
                        let mut hit = res.result;
                        let pk_hex = hit.pubkey.to_hex();
                        if let Ok(full_profile) =
                            crate::stores::profiles::fetch_profile(pk_hex.clone()).await
                        {
                            if nip05_guard.is_stale(req) {
                                return;
                            }
                            let meta = crate::stores::profiles::profile_to_metadata(&full_profile);
                            if meta.name.is_some() {
                                hit.name = meta.name;
                            }
                            if meta.display_name.is_some() {
                                hit.display_name = meta.display_name;
                            }
                            if meta.picture.is_some() {
                                hit.picture = meta.picture;
                            }
                            if meta.nip05.is_some() {
                                hit.nip05 = meta.nip05;
                            }
                        }
                        hit.is_contact = contacts.contains(&hit.pubkey);
                        nip05_direct_hit.set(Some(hit));
                    }
                    _ => {
                        nip05_direct_hit.set(None);
                    }
                }
                nip05_resolving.set(false);
            });
        } else {
            nip05_direct_hit.set(None);
            nip05_resolving.set(false);
        }
    });

    use_effect(move || {
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let relays_applied = *relay::USER_RELAYS_APPLIED.read();
        if !client_initialized || !has_signer || !relays_applied {
            return;
        }
        spawn(async move {
            let contacts = get_contact_pubkeys().await;
            contact_pubkeys.set(contacts);
        });
    });

    // Search effect: cache-first render, then streaming refresh.
    use_effect(move || {
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        let q = query.read().clone();
        let tab = *active_tab.read();
        let limit = *current_limit.read();
        let wot_sort = sort_order.read().wot_sort();
        let spam = *include_spam.read();
        let _refresh_tick = *observer_refresh_tick.read();
        let contacts = contact_pubkeys.peek().clone();
        if !client_initialized || q.is_empty() || query_parser::is_instant_lookup(&q) {
            return;
        }

        engagement_observer.reset();

        let cache_bucket = format!(
            "{}:{}:{}",
            tab.cache_key(),
            match wot_sort {
                WotSort::Rank => "rank",
                WotSort::Recent => "recent",
            },
            if spam { "all" } else { "wot" }
        );

        // Instant cache render (tab switches don't refetch-block); clear stale tab/query results on miss.
        if let Some(cached) = search_results_cache::get_cached(&q, &cache_bucket) {
            results.set(cached.content);
            profile_results.set(cached.profiles);
            searched_query.set(q.clone());
            loading.set(false);
        } else {
            results.set(Vec::new());
            profile_results.set(Vec::new());
            searched_query.set(q.clone());
        }

        if let Some(task) = search_task.write().take() {
            task.cancel();
        }
        let token = stale_guard.bump();

        loading.set(true);
        error.set(None);
        search_relays_unreachable.set(false);

        if tab == SearchTab::People {
            let mut results_sig = results;
            let mut profile_results_sig = profile_results;
            let mut searched_sig = searched_query;
            let mut loading_sig = loading;
            let mut error_sig = error;
            let mut observer_sig = observer_mode;
            let guard = stale_guard;
            let task = spawn(async move {
                let search_result = search_profiles(&q, limit, true).await;
                if guard.is_stale(token) {
                    return;
                }
                observer_sig.set(brainstorm_observer::current_observer_cached());
                searched_sig.set(q.clone());
                match search_result {
                    Ok(profiles) => {
                        profile_results_sig.set(profiles.clone());
                        results_sig.set(Vec::new());
                        search_results_cache::store(&q, &cache_bucket, Vec::new(), profiles);
                        loading_sig.set(false);
                    }
                    Err(e) => {
                        error_sig.set(Some(format!("Search failed: {e}")));
                        loading_sig.set(false);
                    }
                }
            });
            search_task.set(Some(task));
            return;
        }

        let mut results_sig = results;
        let mut searched_sig = searched_query;
        let mut loading_sig = loading;
        let mut error_sig = error;
        let mut unreachable_sig = search_relays_unreachable;
        let mut observer_sig = observer_mode;
        let guard = stale_guard;
        let tab_name = tab.cache_key().to_string();
        let mut batch_results = results_sig;
        let mut batch_searched = searched_sig;
        let batch_guard = stale_guard;
        let batch_guard_token = token;
        let q_for_batch = q.clone();
        let options = ContentSearchOptions {
            sort: wot_sort,
            include_spam: spam,
        };
        let task = spawn(async move {
            let mut first_batch = true;
            let mut seen_ids: HashSet<nostr::event::EventId> = HashSet::new();
            let outcome = search_content_streaming_with_options(
                &q,
                limit,
                &tab_name,
                &contacts,
                options,
                move |batch| {
                    if batch_guard.is_stale(batch_guard_token) {
                        return;
                    }
                    if first_batch {
                        batch_searched.set(q_for_batch.clone());
                    }
                    let mut target = batch_results.write();
                    if first_batch {
                        target.clear();
                        first_batch = false;
                    }
                    for item in batch {
                        if seen_ids.insert(item.event.id) {
                            target.push(item);
                        }
                    }
                },
            )
            .await;
            if guard.is_stale(token) {
                return;
            }
            observer_sig.set(brainstorm_observer::current_observer_cached());
            searched_sig.set(q.clone());
            match outcome {
                Ok((final_results, _)) => {
                    results_sig.set(final_results.clone());
                    search_results_cache::store(&q, &cache_bucket, final_results, Vec::new());
                    loading_sig.set(false);
                }
                Err(e) if e == ERR_SEARCH_RELAYS_UNREACHABLE => {
                    unreachable_sig.set(true);
                    loading_sig.set(false);
                }
                Err(e) => {
                    error_sig.set(Some(format!("Search failed: {e}")));
                    loading_sig.set(false);
                }
            }
        });
        search_task.set(Some(task));
    });

    let tabs = [
        SearchTab::TextNotes,
        SearchTab::Articles,
        SearchTab::Events,
        SearchTab::Photos,
        SearchTab::Videos,
        SearchTab::People,
    ];

    let active_query_str = query.read().clone();
    let searched_query_str = searched_query.read().clone();
    let results_match_active = !active_query_str.is_empty() && searched_query_str == active_query_str;
    let draft_pending_debounce = {
        let d = draft_query.read();
        let trimmed = d.trim();
        !trimmed.is_empty() && trimmed != active_query_str.as_str()
    };

    let sorted_results = use_memo(move || {
        let _wot_rev = *wot_store::WOT_VERSION.read();
        let wot_filter_active = *wot_only.read() && wot_store::is_wot_active();
        let contacts: HashSet<PublicKey> = contact_pubkeys.read().iter().copied().collect();
        let mut sorted: Vec<ContentSearchResult> = results
            .read()
            .iter()
            .filter(|res| {
                if !wot_filter_active {
                    return true;
                }
                wot_store::is_known_or_trusted(&res.event.pubkey.to_hex())
            })
            .cloned()
            .collect();
        for result in &mut sorted {
            result.is_from_contact = contacts.contains(&result.event.pubkey);
        }
        let order = *sort_order.read();
        match order {
            SortOrder::WebOfTrust => {
                sorted.sort_compact_by(|a, b| match (a.server_rank, b.server_rank) {
                    (Some(ra), Some(rb)) => ra.cmp(&rb),
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (None, None) => b
                        .relevance
                        .cmp(&a.relevance)
                        .then_with(|| b.event.created_at.cmp(&a.event.created_at)),
                });
            }
            SortOrder::Newest => {
                sorted.sort_compact_by_key(|b| std::cmp::Reverse(b.event.created_at));
            }
            SortOrder::Oldest => {
                sorted.sort_compact_by_key(|a| a.event.created_at);
            }
            SortOrder::FollowingFirst => {
                sorted.sort_compact_by(|a, b| match (a.is_from_contact, b.is_from_contact) {
                    (true, false) => std::cmp::Ordering::Less,
                    (false, true) => std::cmp::Ordering::Greater,
                    _ => match (a.server_rank, b.server_rank) {
                        (Some(ra), Some(rb)) => ra.cmp(&rb),
                        _ => b.event.created_at.cmp(&a.event.created_at),
                    },
                });
            }
        }
        sorted
    });

    let sorted_people = use_memo(move || {
        let _wot_rev = *wot_store::WOT_VERSION.read();
        let wot_active = wot_store::is_wot_active();
        let wot_filter_active = *wot_only.read() && wot_active;
        let my_pk = auth_store::AUTH_STATE.read().pubkey.clone();
        let mut people: Vec<ProfileSearchResult> = profile_results
            .read()
            .iter()
            .filter(|p| !wot_filter_active || wot_store::is_known_or_trusted(&p.pubkey.to_hex()))
            .cloned()
            .collect();
        if wot_active {
            people.sort_compact_by(|a, b| {
                let ta = wot_author_tier(&a.pubkey.to_hex(), None, my_pk.as_deref());
                let tb = wot_author_tier(&b.pubkey.to_hex(), None, my_pk.as_deref());
                ta.cmp(&tb)
                    .then_with(|| b.is_contact.cmp(&a.is_contact))
                    .then_with(|| b.relevance.cmp(&a.relevance))
            });
        }
        people
    });

    let content_snapshot = if results_match_active {
        sorted_results.read().clone()
    } else {
        Vec::new()
    };
    let people_snapshot = if results_match_active {
        sorted_people.read().clone()
    } else {
        Vec::new()
    };
    let content_head_key = content_snapshot.first().map(|r| r.event.id.to_hex());
    let content_window = use_windowed_list_scoped(
        content_snapshot.len(),
        content_head_key,
        Some(search_list_id.clone()),
        WindowConfig::FEED,
    );
    let visible_content_results = &content_snapshot[content_window.range()];

    let raw_content_count = if results_match_active {
        results.read().len()
    } else {
        0
    };
    let raw_people_count = if results_match_active {
        profile_results.read().len()
    } else {
        0
    };
    let wot_filtered_out_all = *wot_only.read()
        && wot_store::is_wot_active()
        && ((*active_tab.read() == SearchTab::People
            && raw_people_count > 0
            && people_snapshot.is_empty())
            || (*active_tab.read() != SearchTab::People
                && raw_content_count > 0
                && content_snapshot.is_empty()));

    let has_more = results_match_active
        && *current_limit.read() < MAX_LIMIT
        && results.read().len() >= *current_limit.read();

    let saved_searches: Vec<SavedSearchPref> = SETTINGS.resolve().saved_searches().read().clone();
    let draft_trimmed = draft_query.read().trim().to_string();
    let is_current_saved = !draft_trimmed.is_empty()
        && saved_searches
            .iter()
            .any(|s| s.query.trim().eq_ignore_ascii_case(&draft_trimmed));

    let active_since_val = query_parser::active_operator_value(&draft_query.read(), "since:");
    let active_from_val = query_parser::active_operator_value(&draft_query.read(), "from:");
    let active_to_val = query_parser::active_operator_value(&draft_query.read(), "to:");
    let active_since_lower = active_since_val.as_deref().map(str::to_ascii_lowercase);
    let active_date_preset = match active_since_lower.as_deref() {
        Some("24h" | "1d") => Some(DateRangePreset::Last24h),
        Some("7d" | "1w") => Some(DateRangePreset::Last7d),
        Some("30d") => Some(DateRangePreset::Last30d),
        None => Some(DateRangePreset::AllTime),
        _ => None,
    };

    let apply_query_immediate =
        use_callback(move |(next_raw, record_history): (String, bool)| {
            if let Some(task) = debounce_task.write().take() {
                task.cancel();
            }
            let trimmed = next_raw.trim().to_string();
            draft_query.set(next_raw);
            query.set(trimmed.clone());
            current_limit.set(BASE_LIMIT);
            if trimmed.is_empty() {
                searched_query.set(String::new());
                results.set(Vec::new());
                profile_results.set(Vec::new());
                nip05_direct_hit.set(None);
            } else if record_history {
                search_history::add_query(trimmed.clone());
            }
            prev_route_q.set(trimmed.clone());
            nav.replace(Route::Search { q: trimmed });
        });

    let submit_search = move || {
        let trimmed = draft_query.peek().trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        apply_query_immediate.call((trimmed, true));
    };

    let has_draft_query = !draft_query.read().is_empty();
    let chips_snapshot: Vec<RemovableQueryChip> = active_chips.read().clone();
    let direct_nip05 = nip05_direct_hit.read().clone();
    let is_nip05_resolving = *nip05_resolving.read();

    rsx! {
        div { class: "min-h-dynamic-screen pb-mobile-shell sm:pb-safe-player",
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
                div { class: "h-[52px] px-3 sm:px-4 flex items-center gap-2",
                    div { class: "lg:hidden shrink-0",
                        MobileMenuAvatarTrigger {}
                    }
                    div { class: "relative flex-1 min-w-0",
                        div { class: "absolute left-3 top-1/2 -translate-y-1/2 text-muted-foreground pointer-events-none",
                            SearchIcon { class: "w-4 h-4".to_string() }
                        }
                        input {
                            r#type: "text",
                            aria_label: "Search Nostr",
                            placeholder: "Search posts, tags, NIP-05, operators, or paste link…",
                            value: "{draft_query}",
                            class: "w-full h-9 pl-9 pr-16 rounded-full bg-muted/70 border border-border/80 text-sm text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500/40 focus:border-blue-500/50 transition",
                            oninput: move |e| {
                                let next_val = e.value();
                                draft_query.set(next_val.clone());
                                if let Some(task) = debounce_task.write().take() {
                                    task.cancel();
                                }
                                let trimmed = next_val.trim().to_string();
                                if trimmed.is_empty() {
                                    query.set(String::new());
                                    searched_query.set(String::new());
                                    results.set(Vec::new());
                                    profile_results.set(Vec::new());
                                    nip05_direct_hit.set(None);
                                    return;
                                }
                                // Split debounce: 0ms instant for NIP-19 / 64-hex / URL-embedded NIP-19,
                                // 350ms debounce for free-text / operators / NIP-05 queries.
                                if query_parser::is_instant_lookup(&trimmed) {
                                    query.set(trimmed);
                                    current_limit.set(BASE_LIMIT);
                                } else {
                                    let expected = trimmed.clone();
                                    let task = spawn(async move {
                                        crate::platform::timer::sleep_ms(FREE_TEXT_DEBOUNCE_MS)
                                            .await;
                                        if draft_query.peek().trim() == expected.as_str() {
                                            query.set(expected);
                                            current_limit.set(BASE_LIMIT);
                                        }
                                    });
                                    debounce_task.set(Some(task));
                                }
                            },
                            onkeydown: move |evt: KeyboardEvent| {
                                if evt.key() == Key::Enter {
                                    evt.prevent_default();
                                    submit_search();
                                }
                            },
                        }
                        div { class: "absolute right-1.5 top-1/2 -translate-y-1/2 flex items-center gap-0.5",
                            if has_draft_query {
                                button {
                                    r#type: "button",
                                    aria_label: if is_current_saved { "Remove saved search" } else { "Save search" },
                                    title: if is_current_saved { "Remove from saved searches" } else { "Save this search" },
                                    class: if is_current_saved {
                                        "p-1 rounded-full text-amber-500 hover:bg-accent transition cursor-pointer"
                                    } else {
                                        "p-1 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer"
                                    },
                                    onclick: move |_| {
                                        let target = draft_query.peek().trim().to_string();
                                        if target.is_empty() {
                                            return;
                                        }
                                        let mut next = SETTINGS
                                            .resolve()
                                            .saved_searches()
                                            .peek()
                                            .clone();
                                        if let Some(pos) = next
                                            .iter()
                                            .position(|s| s.query.trim().eq_ignore_ascii_case(&target))
                                        {
                                            next.remove(pos);
                                        } else {
                                            next.insert(
                                                0,
                                                SavedSearchPref {
                                                    query: target,
                                                    label: None,
                                                    created_at: crate::platform::timestamp::now_secs(),
                                                },
                                            );
                                        }
                                        spawn(async move {
                                            settings_store::update_saved_searches(next).await;
                                        });
                                    },
                                    if is_current_saved {
                                        StarFilledIcon { class: "w-3.5 h-3.5".to_string() }
                                    } else {
                                        StarIcon { class: "w-3.5 h-3.5".to_string() }
                                    }
                                }
                                button {
                                    r#type: "button",
                                    aria_label: "Clear search query",
                                    class: "p-1 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                    onclick: move |_| {
                                        apply_query_immediate.call((String::new(), false));
                                    },
                                    XIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                            }
                        }
                    }
                    WotTogglePill {
                        active: *wot_only.read(),
                        compact: true,
                        on_toggle: move |_| {
                            let cur = *wot_only.peek();
                            wot_only.set(!cur);
                        },
                    }
                    div { class: "lg:hidden shrink-0",
                        PublishQueueIndicator {}
                    }
                }

                // Inline removable filter chips for active parsed operators
                if !chips_snapshot.is_empty() {
                    div { class: "px-3 sm:px-4 pb-2 flex flex-wrap gap-1.5",
                        for (chip_idx, chip) in chips_snapshot.iter().enumerate() {
                            {
                                let chip_label = chip.label.clone();
                                let chip_indices = chip.token_indices.clone();
                                let is_warn = chip.is_warning;
                                rsx! {
                                    span {
                                        key: "{chip_idx}-{chip_label}",
                                        class: if is_warn {
                                            "inline-flex items-center gap-1 text-[11px] font-medium pl-2 pr-1 py-0.5 bg-amber-500/12 text-amber-700 dark:text-amber-300 rounded-full"
                                        } else {
                                            "inline-flex items-center gap-1 text-[11px] font-medium pl-2 pr-1 py-0.5 bg-blue-500/12 text-blue-600 dark:text-blue-400 rounded-full"
                                        },
                                        span { "{chip_label}" }
                                        button {
                                            r#type: "button",
                                            aria_label: "Remove filter {chip_label}",
                                            class: "p-0.5 rounded-full hover:bg-foreground/10 transition cursor-pointer",
                                            onclick: move |_| {
                                                let cur = draft_query.peek().clone();
                                                let updated = query_parser::remove_chip_tokens(
                                                    &cur,
                                                    &chip_indices,
                                                );
                                                apply_query_immediate.call((updated, false));
                                            },
                                            XIcon { class: "w-3 h-3".to_string() }
                                        }
                                    }
                                }
                            }
                        }
                    }
                } else {
                    match &*detected_type.read() {
                        query_parser::SearchType::Hashtag(tag) => rsx! {
                            div { class: "px-3 sm:px-4 pb-2 flex flex-wrap gap-1.5",
                                span { class: "inline-flex items-center gap-1 text-[11px] font-medium pl-2 pr-1 py-0.5 bg-blue-500/12 text-blue-600 dark:text-blue-400 rounded-full",
                                    span { "#{tag}" }
                                    button {
                                        r#type: "button",
                                        aria_label: "Clear hashtag filter",
                                        class: "p-0.5 rounded-full hover:bg-foreground/10 transition cursor-pointer",
                                        onclick: move |_| {
                                            apply_query_immediate.call((String::new(), false));
                                        },
                                        XIcon { class: "w-3 h-3".to_string() }
                                    }
                                }
                            }
                        },
                        query_parser::SearchType::Nip05Lookup { address, .. } => rsx! {
                            div { class: "px-3 sm:px-4 pb-2 flex flex-wrap gap-1.5",
                                span { class: "inline-flex items-center gap-1 text-[11px] font-medium pl-2 pr-1 py-0.5 bg-emerald-500/12 text-emerald-700 dark:text-emerald-400 rounded-full",
                                    span { "NIP-05: {address}" }
                                    button {
                                        r#type: "button",
                                        aria_label: "Clear NIP-05 lookup",
                                        class: "p-0.5 rounded-full hover:bg-foreground/10 transition cursor-pointer",
                                        onclick: move |_| {
                                            apply_query_immediate.call((String::new(), false));
                                        },
                                        XIcon { class: "w-3 h-3".to_string() }
                                    }
                                }
                            }
                        },
                        _ => rsx! {},
                    }
                }

                // Quick Date range (`24h`, `7d`, `30d`, `All time`), Author/People picker, and Saved Searches popover
                div { class: "px-3 sm:px-4 pb-2 flex flex-wrap items-center gap-1.5 text-xs",
                    div { class: "inline-flex items-center gap-1 bg-muted/60 border border-border/70 rounded-full p-0.5",
                        ClockIcon { class: "w-3 h-3 text-muted-foreground ml-1.5 mr-0.5 shrink-0".to_string() }
                        for preset in [
                            DateRangePreset::Last24h,
                            DateRangePreset::Last7d,
                            DateRangePreset::Last30d,
                            DateRangePreset::AllTime,
                        ] {
                            {
                                let is_selected = active_date_preset == Some(preset);
                                rsx! {
                                    button {
                                        key: "{preset.label()}",
                                        r#type: "button",
                                        class: if is_selected {
                                            "px-2 py-0.5 rounded-full bg-card text-foreground font-medium shadow-xs transition cursor-pointer"
                                        } else {
                                            "px-2 py-0.5 rounded-full text-muted-foreground hover:text-foreground transition cursor-pointer"
                                        },
                                        onclick: move |_| {
                                            let cur = draft_query.peek().clone();
                                            let replacement =
                                                preset.since_value().map(|v| format!("since:{v}"));
                                            let next = query_parser::set_or_replace_operator(
                                                &cur,
                                                &["since:", "until:"],
                                                replacement.as_deref(),
                                            );
                                            apply_query_immediate.call((next, false));
                                        },
                                        "{preset.label()}"
                                    }
                                }
                            }
                        }
                    }

                    // Author / People filter picker
                    div { class: "relative",
                        button {
                            r#type: "button",
                            class: if active_from_val.is_some() || active_to_val.is_some() {
                                "inline-flex items-center gap-1 px-2.5 py-1 rounded-full border border-blue-500/40 bg-blue-500/12 text-blue-600 dark:text-blue-400 font-medium transition cursor-pointer"
                            } else {
                                "inline-flex items-center gap-1 px-2.5 py-1 rounded-full border border-border bg-card text-muted-foreground hover:text-foreground hover:bg-accent/50 transition cursor-pointer"
                            },
                            onclick: move |_| {
                                let cur = *show_author_picker.peek();
                                show_author_picker.set(!cur);
                            },
                            UserIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                            span {
                                if active_from_val.is_some() {
                                    "Author filtered"
                                } else if active_to_val.is_some() {
                                    "Mention filtered"
                                } else {
                                    "Author"
                                }
                            }
                            ChevronDownIcon { class: "w-3 h-3 opacity-75".to_string() }
                        }
                        if *show_author_picker.read() {
                            PopoverBackdrop {
                                on_close: move |_| show_author_picker.set(false),
                            }
                            div {
                                class: "absolute left-0 top-full mt-1.5 w-72 rounded-2xl bg-card border border-border shadow-xl z-50 p-2.5 space-y-2",
                                role: "dialog",
                                aria_label: "Filter by person",
                                div { class: "flex items-center gap-1 p-0.5 rounded-lg bg-muted/70",
                                    button {
                                        r#type: "button",
                                        class: if *author_filter_mode.read() == AuthorFilterMode::From {
                                            "flex-1 py-1 rounded-md text-xs font-medium bg-card text-foreground shadow-xs cursor-pointer"
                                        } else {
                                            "flex-1 py-1 rounded-md text-xs text-muted-foreground hover:text-foreground cursor-pointer"
                                        },
                                        onclick: move |_| author_filter_mode.set(AuthorFilterMode::From),
                                        "From author"
                                    }
                                    button {
                                        r#type: "button",
                                        class: if *author_filter_mode.read() == AuthorFilterMode::To {
                                            "flex-1 py-1 rounded-md text-xs font-medium bg-card text-foreground shadow-xs cursor-pointer"
                                        } else {
                                            "flex-1 py-1 rounded-md text-xs text-muted-foreground hover:text-foreground cursor-pointer"
                                        },
                                        onclick: move |_| author_filter_mode.set(AuthorFilterMode::To),
                                        "Mentioning (to:)"
                                    }
                                }
                                input {
                                    r#type: "text",
                                    aria_label: "Filter people by name, NIP-05, or npub",
                                    placeholder: "Name, NIP-05, or npub…",
                                    value: "{author_picker_input}",
                                    class: "w-full h-8 px-2.5 rounded-lg bg-muted/60 border border-border text-xs text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                                    oninput: move |e| author_picker_input.set(e.value()),
                                    onkeydown: move |evt: KeyboardEvent| {
                                        if evt.key() == Key::Enter {
                                            evt.prevent_default();
                                            let raw_val = author_picker_input.peek().trim().to_string();
                                            if raw_val.is_empty() {
                                                return;
                                            }
                                            let prefix = match *author_filter_mode.peek() {
                                                AuthorFilterMode::From => "from:",
                                                AuthorFilterMode::To => "to:",
                                            };
                                            let cur = draft_query.peek().clone();
                                            let next = query_parser::set_or_replace_operator(
                                                &cur,
                                                &[prefix],
                                                Some(&format!("{prefix}{raw_val}")),
                                            );
                                            author_picker_input.set(String::new());
                                            show_author_picker.set(false);
                                            apply_query_immediate.call((next, false));
                                        }
                                    },
                                }
                                div { class: "max-h-52 overflow-y-auto scrollbar-styled divide-y divide-border/50",
                                    for candidate in author_picker_candidates.read().iter() {
                                        {
                                            let pk = candidate.pubkey;
                                            let pk_hex = pk.to_hex();
                                            let display_name = candidate.get_display_name();
                                            let nip05 = candidate.nip05.clone();
                                            let picture = candidate.picture.clone();
                                            rsx! {
                                                button {
                                                    key: "{pk_hex}",
                                                    r#type: "button",
                                                    class: "w-full py-1.5 px-1.5 flex items-center gap-2 hover:bg-accent/60 rounded-lg text-left transition cursor-pointer",
                                                    onclick: move |_| {
                                                        let npub = pk
                                                            .to_bech32()
                                                            .unwrap_or_else(|_| pk.to_hex());
                                                        let prefix = match *author_filter_mode.peek() {
                                                            AuthorFilterMode::From => "from:",
                                                            AuthorFilterMode::To => "to:",
                                                        };
                                                        let cur = draft_query.peek().clone();
                                                        let next = query_parser::set_or_replace_operator(
                                                            &cur,
                                                            &[prefix],
                                                            Some(&format!("{prefix}{npub}")),
                                                        );
                                                        author_picker_input.set(String::new());
                                                        show_author_picker.set(false);
                                                        apply_query_immediate.call((next, false));
                                                    },
                                                    UserAvatar {
                                                        picture,
                                                        name: display_name.clone(),
                                                        class: "w-7 h-7 rounded-full shrink-0".to_string(),
                                                        author_pubkey: Some(pk_hex.clone()),
                                                    }
                                                    div { class: "min-w-0 flex-1",
                                                        div { class: "text-xs font-medium text-foreground truncate",
                                                            "{display_name}"
                                                        }
                                                        if let Some(ref addr) = nip05 {
                                                            div { class: "text-[11px] text-muted-foreground truncate",
                                                                "{addr}"
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                                if active_from_val.is_some() || active_to_val.is_some() {
                                    button {
                                        r#type: "button",
                                        class: "w-full py-1.5 text-xs font-medium text-destructive hover:bg-destructive/10 rounded-lg transition cursor-pointer",
                                        onclick: move |_| {
                                            let cur = draft_query.peek().clone();
                                            let next = query_parser::set_or_replace_operator(
                                                &cur,
                                                &["from:", "to:"],
                                                None,
                                            );
                                            show_author_picker.set(false);
                                            apply_query_immediate.call((next, false));
                                        },
                                        "Clear person filter"
                                    }
                                }
                            }
                        }
                    }

                    // Saved Searches quick popover button (always reachable while browsing results)
                    div { class: "relative ml-auto",
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full border border-border bg-card text-muted-foreground hover:text-foreground hover:bg-accent/50 transition cursor-pointer",
                            onclick: move |_| {
                                let cur = *show_saved_popover.peek();
                                show_saved_popover.set(!cur);
                            },
                            BookmarkIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                            span { "Saved" }
                            if !saved_searches.is_empty() {
                                span { class: "px-1.5 py-0 rounded-full bg-muted text-[10px] font-semibold text-foreground",
                                    "{saved_searches.len()}"
                                }
                            }
                        }
                        if *show_saved_popover.read() {
                            PopoverBackdrop {
                                on_close: move |_| {
                                    show_saved_popover.set(false);
                                    renaming_saved_idx.set(None);
                                },
                            }
                            div {
                                class: "absolute right-0 top-full mt-1.5 w-80 rounded-2xl bg-card border border-border shadow-xl z-50 p-3 space-y-2",
                                role: "dialog",
                                aria_label: "Saved searches",
                                div { class: "flex items-center justify-between gap-2",
                                    span { class: "text-xs font-semibold text-foreground",
                                        "Saved Searches"
                                    }
                                    if !draft_trimmed.is_empty() && !is_current_saved {
                                        button {
                                            r#type: "button",
                                            class: "text-[11px] font-medium text-blue-600 dark:text-blue-400 hover:underline cursor-pointer",
                                            onclick: move |_| {
                                                let target = draft_query.peek().trim().to_string();
                                                if target.is_empty() {
                                                    return;
                                                }
                                                let mut next = SETTINGS
                                                    .resolve()
                                                    .saved_searches()
                                                    .peek()
                                                    .clone();
                                                if !next
                                                    .iter()
                                                    .any(|s| s.query.trim().eq_ignore_ascii_case(&target))
                                                {
                                                    next.insert(
                                                        0,
                                                        SavedSearchPref {
                                                            query: target,
                                                            label: None,
                                                            created_at:
                                                                crate::platform::timestamp::now_secs(),
                                                        },
                                                    );
                                                    spawn(async move {
                                                        settings_store::update_saved_searches(next)
                                                            .await;
                                                    });
                                                }
                                            },
                                            "+ Save current"
                                        }
                                    }
                                }
                                if saved_searches.is_empty() {
                                    p { class: "text-xs text-muted-foreground py-3 text-center",
                                        "No saved searches yet. Click the star in the search bar to save a query."
                                    }
                                } else {
                                    div { class: "max-h-64 overflow-y-auto scrollbar-styled divide-y divide-border/50",
                                        for (idx, item) in saved_searches.iter().enumerate() {
                                            {
                                                let item_query = item.query.clone();
                                                let item_label = item.label.clone();
                                                let display_title = item_label
                                                    .clone()
                                                    .filter(|l| !l.trim().is_empty())
                                                    .unwrap_or_else(|| item_query.clone());
                                                let is_renaming = *renaming_saved_idx.read() == Some(idx);
                                                let query_for_run = item_query.clone();
                                                let label_for_edit = item_label.clone().unwrap_or_else(|| item_query.clone());
                                                rsx! {
                                                    div {
                                                        key: "pop-saved-{idx}-{item_query}",
                                                        class: "py-1.5 flex items-center gap-1.5",
                                                        if is_renaming {
                                                            input {
                                                                r#type: "text",
                                                                aria_label: "Saved search label",
                                                                value: "{rename_saved_draft}",
                                                                class: "flex-1 min-w-0 h-7 px-2 rounded-lg bg-muted/70 border border-border text-xs text-foreground",
                                                                oninput: move |e| rename_saved_draft.set(e.value()),
                                                                onkeydown: move |evt: KeyboardEvent| {
                                                                    if evt.key() == Key::Enter {
                                                                        evt.prevent_default();
                                                                        let new_label = rename_saved_draft.peek().trim().to_string();
                                                                        let mut next = SETTINGS.resolve().saved_searches().peek().clone();
                                                                        if let Some(entry) = next.get_mut(idx) {
                                                                            entry.label = (!new_label.is_empty()).then_some(new_label);
                                                                        }
                                                                        renaming_saved_idx.set(None);
                                                                        spawn(async move {
                                                                            settings_store::update_saved_searches(next).await;
                                                                        });
                                                                    } else if evt.key() == Key::Escape {
                                                                        renaming_saved_idx.set(None);
                                                                    }
                                                                },
                                                            }
                                                            button {
                                                                r#type: "button",
                                                                aria_label: "Save rename",
                                                                class: "p-1 rounded-md text-emerald-600 dark:text-emerald-400 hover:bg-accent cursor-pointer",
                                                                onclick: move |_| {
                                                                    let new_label = rename_saved_draft.peek().trim().to_string();
                                                                    let mut next = SETTINGS.resolve().saved_searches().peek().clone();
                                                                    if let Some(entry) = next.get_mut(idx) {
                                                                        entry.label = (!new_label.is_empty()).then_some(new_label);
                                                                    }
                                                                    renaming_saved_idx.set(None);
                                                                    spawn(async move {
                                                                        settings_store::update_saved_searches(next).await;
                                                                    });
                                                                },
                                                                CheckIcon { class: "w-3.5 h-3.5".to_string() }
                                                            }
                                                        } else {
                                                            button {
                                                                r#type: "button",
                                                                class: "flex-1 min-w-0 text-left px-1.5 py-1 rounded-lg hover:bg-accent/60 transition cursor-pointer",
                                                                onclick: move |_| {
                                                                    show_saved_popover.set(false);
                                                                    apply_query_immediate.call((query_for_run.clone(), true));
                                                                },
                                                                div { class: "text-xs font-medium text-foreground truncate",
                                                                    "{display_title}"
                                                                }
                                                                if item_label.as_ref().is_some_and(|l| !l.trim().is_empty() && l != &item_query) {
                                                                    div { class: "text-[11px] text-muted-foreground truncate",
                                                                        "{item_query}"
                                                                    }
                                                                }
                                                            }
                                                            button {
                                                                r#type: "button",
                                                                aria_label: "Rename saved search",
                                                                class: "p-1 rounded-md text-muted-foreground hover:text-foreground hover:bg-accent cursor-pointer shrink-0",
                                                                onclick: move |_| {
                                                                    rename_saved_draft.set(label_for_edit.clone());
                                                                    renaming_saved_idx.set(Some(idx));
                                                                },
                                                                EditIcon { class: "w-3.5 h-3.5".to_string() }
                                                            }
                                                            button {
                                                                r#type: "button",
                                                                aria_label: "Remove saved search",
                                                                class: "p-1 rounded-md text-muted-foreground hover:text-destructive hover:bg-destructive/10 cursor-pointer shrink-0",
                                                                onclick: move |_| {
                                                                    let mut next = SETTINGS.resolve().saved_searches().peek().clone();
                                                                    if idx < next.len() {
                                                                        next.remove(idx);
                                                                        spawn(async move {
                                                                            settings_store::update_saved_searches(next).await;
                                                                        });
                                                                    }
                                                                },
                                                                TrashIcon { class: "w-3.5 h-3.5".to_string() }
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
                }

                div { class: "flex border-t border-border/50 overflow-x-auto scrollbar-hide px-1",
                    for tab in tabs.iter() {
                        {
                            let tab_value = *tab;
                            let is_active = *active_tab.read() == tab_value;
                            rsx! {
                                button {
                                    key: "{tab.label()}",
                                    r#type: "button",
                                    class: if is_active {
                                        "px-4 sm:px-5 py-2.5 text-sm font-semibold border-b-2 border-blue-500 text-blue-600 dark:text-blue-400 whitespace-nowrap transition cursor-pointer"
                                    } else {
                                        "px-4 sm:px-5 py-2.5 text-sm font-medium border-b-2 border-transparent text-muted-foreground hover:text-foreground whitespace-nowrap transition cursor-pointer"
                                    },
                                    onclick: move |_| {
                                        active_tab.set(tab_value);
                                    },
                                    "{tab.label()}"
                                }
                            }
                        }
                    }
                }
            }

            // Direct NIP-05 lookup match banner (works across all tabs)
            if is_nip05_resolving {
                div { class: "px-4 py-3 border-b border-border/60 bg-muted/30 text-xs text-muted-foreground flex items-center gap-2",
                    span { class: "w-2 h-2 rounded-full bg-emerald-500 animate-pulse" }
                    "Resolving NIP-05 identifier…"
                }
            } else if let Some(ref hit) = direct_nip05 {
                {
                    let pk_hex = hit.pubkey.to_hex();
                    let display_name = hit.get_display_name();
                    let nip05_addr = hit.nip05.clone();
                    let picture = hit.picture.clone();
                    let is_contact = hit.is_contact;
                    let nav_hit = nav;
                    let pk_for_click = pk_hex.clone();
                    let name_for_click = display_name.clone();
                    rsx! {
                        div {
                            class: "px-4 py-3 border-b border-border bg-emerald-500/5 hover:bg-emerald-500/10 transition flex items-center justify-between gap-3 cursor-pointer",
                            role: "button",
                            tabindex: "0",
                            onclick: move |_| {
                                search_history::add_profile(pk_for_click.clone(), name_for_click.clone());
                                nav_hit.push(Route::AddressViewer {
                                    address: crate::utils::nips::nip19_urls::profile_route_id(
                                        &pk_for_click,
                                    ),
                                });
                            },
                            div { class: "flex items-center gap-3 min-w-0",
                                UserAvatar {
                                    picture,
                                    name: display_name.clone(),
                                    class: "w-10 h-10 rounded-full shrink-0".to_string(),
                                    author_pubkey: Some(pk_hex.clone()),
                                }
                                div { class: "min-w-0",
                                    div { class: "text-sm font-semibold text-foreground flex items-center gap-1.5 truncate",
                                        span { class: "truncate", "{display_name}" }
                                        WotAuthorCue { author_pubkey: pk_hex.clone() }
                                    }
                                    if let Some(ref addr) = nip05_addr {
                                        div { class: "text-xs text-muted-foreground truncate",
                                            Nip05Badge {
                                                pubkey: pk_hex.clone(),
                                                nip05: addr.clone(),
                                                show_address: true,
                                            }
                                        }
                                    }
                                }
                            }
                            span { class: "shrink-0 text-xs font-medium px-2.5 py-1 rounded-full bg-emerald-500/15 text-emerald-700 dark:text-emerald-300",
                                if is_contact { "Following · Open profile" } else { "Open profile" }
                            }
                        }
                    }
                }
            }

            if !active_query_str.is_empty() && brainstorm_observer::is_brainstorm_wot_enabled() {
                {
                    let has_wot_relay = {
                        let list = relay::SEARCH_RELAYS.read();
                        if list.is_empty() {
                            true
                        } else {
                            list.iter()
                                .any(|u| relay::nip11_info::supports_wot_observer(u))
                        }
                    };
                    let mode = observer_mode.read().clone();
                    let dismissed = *dismiss_pov_hint.read();
                    let signed_in = auth_store::AUTH_STATE.read().is_authenticated
                        && *nostr_client::HAS_SIGNER.read();
                    rsx! {
                        if has_wot_relay {
                            div { class: "px-4 py-2 bg-muted/25 border-b border-border/60 flex flex-wrap items-center justify-between gap-2 text-xs text-muted-foreground",
                                match mode {
                                    ObserverMode::Personalized { .. } => rsx! {
                                        span { class: "inline-flex items-center gap-1.5 text-emerald-700 dark:text-emerald-400 font-medium",
                                            span { class: "w-1.5 h-1.5 rounded-full bg-emerald-500" }
                                            "Ranked by your Web of Trust"
                                        }
                                    },
                                    ObserverMode::HouseDefault { user_unprovisioned: true, .. } if signed_in && !dismissed => rsx! {
                                        div { class: "flex flex-wrap items-center gap-2",
                                            span { "Using global Web of Trust —" }
                                            a {
                                                href: crate::services::brainstorm::SETUP_ACTIVATE_URL,
                                                target: "_blank",
                                                rel: "noopener noreferrer",
                                                class: "text-blue-600 dark:text-blue-400 hover:underline font-medium",
                                                "personalize yours at brainstorm.world"
                                            }
                                            button {
                                                r#type: "button",
                                                class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full border border-border bg-card hover:bg-accent text-foreground transition cursor-pointer",
                                                onclick: move |_| {
                                                    if let Some(pk) = auth_store::AUTH_STATE.peek().pubkey.clone() {
                                                        brainstorm_observer::invalidate_pov_status(&pk);
                                                    }
                                                    let next = *observer_refresh_tick.peek() + 1;
                                                    observer_refresh_tick.set(next);
                                                },
                                                RefreshIcon { class: "w-3 h-3".to_string() }
                                                "Refresh"
                                            }
                                            button {
                                                r#type: "button",
                                                aria_label: "Dismiss Web of Trust hint",
                                                class: "p-1 rounded-full hover:bg-accent hover:text-foreground transition cursor-pointer",
                                                onclick: move |_| dismiss_pov_hint.set(true),
                                                XIcon { class: "w-3.5 h-3.5".to_string() }
                                            }
                                        }
                                    },
                                    _ => rsx! {
                                        span { class: "inline-flex items-center gap-1.5",
                                            ShieldIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                                            "Ranked by Brainstorm Web of Trust"
                                        }
                                    },
                                }
                            }
                        }
                    }
                }
            }

            if *search_relays_unreachable.read() {
                div { class: "p-4",
                    div { class: "p-4 bg-amber-500/10 border border-amber-500/30 text-amber-700 dark:text-amber-300 rounded-2xl text-sm flex items-start sm:items-center justify-between gap-3",
                        div { class: "flex items-start gap-2.5",
                            AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                            span {
                                "No NIP-50 search relays reachable — full-text search is unavailable. Hashtag and local results still work."
                            }
                        }
                        Link {
                            to: Route::SettingsRelays {},
                            class: "shrink-0 text-xs font-semibold underline underline-offset-2 hover:opacity-80",
                            "Relay Settings"
                        }
                    }
                }
            }

            if let Some(err) = error.read().as_ref() {
                div { class: "p-4",
                    div { class: "p-4 bg-destructive/10 border border-destructive/30 text-destructive rounded-2xl text-sm flex items-start gap-2.5",
                        AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                        span { "{err}" }
                    }
                }
            }

            if (*loading.read() || draft_pending_debounce) && raw_content_count == 0 && raw_people_count == 0 {
                div { class: "divide-y divide-border",
                    match *active_tab.read() {
                        SearchTab::Photos => rsx! {
                            div { class: "p-4 space-y-4",
                                for i in 0..3 {
                                    PhotoCardSkeleton { key: "photo-sk-{i}" }
                                }
                            }
                        },
                        SearchTab::Videos => rsx! {
                            for i in 0..3 {
                                VideoCardSkeleton { key: "video-sk-{i}" }
                            }
                        },
                        SearchTab::People => rsx! {
                            for i in 0..6 {
                                div { key: "people-sk-{i}", class: "px-4 py-3 flex items-center gap-3 animate-pulse",
                                    div { class: "w-10 h-10 rounded-full bg-muted shrink-0" }
                                    div { class: "flex-1 space-y-2",
                                        div { class: "h-3.5 w-36 bg-muted rounded-full" }
                                        div { class: "h-3 w-24 bg-muted/70 rounded-full" }
                                    }
                                }
                            }
                        },
                        _ => rsx! {
                            for i in 0..5 {
                                NoteCardSkeleton { key: "note-sk-{i}" }
                            }
                        },
                    }
                }
            }

            if wot_filtered_out_all {
                div { class: "flex flex-col items-center justify-center py-16 px-6 text-center",
                    div { class: "w-14 h-14 rounded-full nb-orb-surface text-emerald-500 flex items-center justify-center mb-4",
                        ShieldIcon { class: "w-6 h-6".to_string() }
                    }
                    h3 { class: "text-base font-semibold text-foreground mb-1",
                        "No matches in your Web of Trust"
                    }
                    p { class: "text-sm text-muted-foreground max-w-sm mb-4",
                        "Results were found outside your current trust graph."
                    }
                    button {
                        r#type: "button",
                        class: "px-4 py-2 rounded-full bg-blue-500 hover:bg-blue-600 text-white text-sm font-semibold shadow-sm shadow-blue-500/25 transition cursor-pointer",
                        onclick: move |_| wot_only.set(false),
                        "Show all results"
                    }
                }
            } else if !*loading.read()
                && !draft_pending_debounce
                && raw_content_count == 0
                && raw_people_count == 0
                && direct_nip05.is_none()
                && !active_query_str.is_empty()
            {
                div { class: "flex flex-col items-center justify-center py-16 px-6 text-center",
                    div { class: "w-14 h-14 rounded-full nb-orb-surface text-blue-500 flex items-center justify-center mb-4",
                        SearchIcon { class: "w-6 h-6".to_string() }
                    }
                    h3 { class: "text-base font-semibold text-foreground mb-1", "No results found" }
                    p { class: "text-sm text-muted-foreground max-w-md",
                        "Try searching with different keywords or switch to another tab."
                    }
                }
            }

            if *active_tab.read() == SearchTab::People && !people_snapshot.is_empty() {
                {render_people_results(&people_snapshot)}
            }

            if *active_tab.read() != SearchTab::People && !content_snapshot.is_empty() {
                div {
                    div { class: "px-4 py-2.5 bg-muted/25 border-b border-border/60 flex flex-wrap items-center justify-between gap-2",
                        p { class: "text-xs sm:text-sm text-muted-foreground",
                            "{content_snapshot.len()} {active_tab.read().label().to_lowercase()}"
                            if *loading.read() || draft_pending_debounce {
                                span { class: "mx-1.5", "·" }
                                span { class: "animate-pulse",
                                    if draft_pending_debounce { "updating…" } else { "streaming…" }
                                }
                            }
                        }
                        div { class: "flex items-center gap-2",
                            button {
                                r#type: "button",
                                class: if *include_spam.read() {
                                    "px-2.5 py-1 text-xs font-medium rounded-full border border-amber-500/40 bg-amber-500/12 text-amber-700 dark:text-amber-300 transition cursor-pointer"
                                } else {
                                    "px-2.5 py-1 text-xs font-medium rounded-full border border-border bg-card text-muted-foreground hover:text-foreground hover:bg-accent/50 transition cursor-pointer"
                                },
                                onclick: move |_| {
                                    let current = *include_spam.peek();
                                    include_spam.set(!current);
                                },
                                "Include unranked"
                            }
                            div { class: "relative",
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1.5 px-3 py-1 text-xs font-medium bg-card border border-border rounded-full hover:bg-accent/50 text-foreground transition cursor-pointer",
                                    onclick: move |_| {
                                        let current = *show_sort_dropdown.peek();
                                        show_sort_dropdown.set(!current);
                                    },
                                    FilterIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                                    span { "{sort_order.read().label()}" }
                                    ChevronDownIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                                }
                                if *show_sort_dropdown.read() {
                                    PopoverBackdrop {
                                        on_close: move |_| show_sort_dropdown.set(false),
                                    }
                                    div {
                                        class: "absolute right-0 top-full mt-1.5 w-48 rounded-2xl bg-card border border-border shadow-xl z-50 py-1.5 scrollbar-styled overflow-y-auto",
                                        role: "menu",
                                        aria_label: "Sort order",
                                        div { class: "px-3 py-1 text-[11px] font-semibold uppercase tracking-wider text-muted-foreground",
                                            "Sort by"
                                        }
                                        for option in [
                                            SortOrder::WebOfTrust,
                                            SortOrder::FollowingFirst,
                                            SortOrder::Newest,
                                            SortOrder::Oldest,
                                        ] {
                                            {
                                                let is_selected = *sort_order.read() == option;
                                                rsx! {
                                                    button {
                                                        key: "{option.label()}",
                                                        r#type: "button",
                                                        role: "menuitem",
                                                        class: if is_selected {
                                                            "w-full px-3.5 py-2 text-sm text-left bg-blue-500/12 text-blue-600 dark:text-blue-400 font-medium flex items-center justify-between cursor-pointer"
                                                        } else {
                                                            "w-full px-3.5 py-2 text-sm text-left hover:bg-accent/60 text-foreground flex items-center justify-between transition cursor-pointer"
                                                        },
                                                        onclick: move |_| {
                                                            sort_order.set(option);
                                                            show_sort_dropdown.set(false);
                                                        },
                                                        span { "{option.label()}" }
                                                        if is_selected {
                                                            CheckIcon { class: "w-4 h-4 text-blue-500 shrink-0".to_string() }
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

                    div { id: "{search_list_id}", class: "divide-y divide-border",
                        if content_window.top_spacer_px > 0.0 {
                            div {
                                aria_hidden: "true",
                                style: "height: {content_window.top_spacer_px:.0}px;",
                            }
                        }
                        for (offset, result) in visible_content_results.iter().enumerate() {
                            {
                                let event_clone = result.event.clone();
                                let event_id_hex = result.event.id.to_hex();
                                let is_from_contact = result.is_from_contact;
                                let tab = *active_tab.read();
                                rsx! {
                                    div {
                                        key: "{event_id_hex}",
                                        class: if is_from_contact {
                                            "nb-virtual-item relative border-l-2 border-l-blue-500"
                                        } else {
                                            "nb-virtual-item relative"
                                        },
                                        "data-virtual-index": "{content_window.start + offset}",
                                        match tab {
                                            SearchTab::TextNotes | SearchTab::Articles => rsx! {
                                                NoteCard {
                                                    event: event_clone,
                                                    collapsible: true,
                                                    managed_counts: true,
                                                    show_wot_cue: true,
                                                    cached_muted_posts: cached_muted_posts.read().clone(),
                                                    cached_blocked_users: cached_blocked_users.read().clone(),
                                                    cached_muted_words: cached_muted_words.read().clone(),
                                                }
                                            },
                                            SearchTab::Events => rsx! {
                                                div { class: "px-4 py-2 space-y-2",
                                                    NoteFollowReportBanner { event_id: event_id_hex.clone() }
                                                    if event_clone.kind.as_u16() == nostrblue_protocol::nip52::KIND_CALENDAR {
                                                        if let Ok(cal) = crate::utils::nip52::parse_calendar(&event_clone) {
                                                            crate::components::calendar::CalendarCollectionCard {
                                                                calendar: cal,
                                                            }
                                                        } else {
                                                            NoteCard {
                                                                event: event_clone,
                                                                collapsible: true,
                                                                managed_counts: true,
                                                                show_wot_cue: true,
                                                                cached_muted_posts: cached_muted_posts.read().clone(),
                                                                cached_blocked_users: cached_blocked_users.read().clone(),
                                                                cached_muted_words: cached_muted_words.read().clone(),
                                                            }
                                                        }
                                                    } else if let Ok(cal_ev) = crate::utils::nip52::parse_calendar_event(&event_clone) {
                                                        crate::components::calendar::CalendarEventEmbedCard {
                                                            event: cal_ev,
                                                            compact: false,
                                                            show_rsvp_row: true,
                                                            show_save: true,
                                                        }
                                                    } else {
                                                        NoteCard {
                                                            event: event_clone,
                                                            collapsible: true,
                                                            managed_counts: true,
                                                            show_wot_cue: true,
                                                            cached_muted_posts: cached_muted_posts.read().clone(),
                                                            cached_blocked_users: cached_blocked_users.read().clone(),
                                                            cached_muted_words: cached_muted_words.read().clone(),
                                                        }
                                                    }
                                                }
                                            },
                                            SearchTab::Photos => rsx! {
                                                div { class: "px-4 py-2",
                                                    PhotoCard {
                                                        event: event_clone,
                                                        show_wot_cue: true,
                                                    }
                                                }
                                            },
                                            SearchTab::Videos => rsx! {
                                                VideoCard { event: event_clone }
                                            },
                                            SearchTab::People => rsx! {},
                                        }
                                    }
                                }
                            }
                        }
                        if content_window.bottom_spacer_px > 0.0 {
                            div {
                                aria_hidden: "true",
                                style: "height: {content_window.bottom_spacer_px:.0}px;",
                            }
                        }
                    }

                    if has_more {
                        div { class: "p-5 text-center",
                            button {
                                r#type: "button",
                                class: "px-6 py-2 text-sm font-medium bg-card border border-border rounded-full hover:bg-accent/60 text-foreground transition disabled:opacity-50 cursor-pointer",
                                disabled: *loading.read(),
                                onclick: move |_| {
                                    let next = (*current_limit.peek() + BASE_LIMIT).min(MAX_LIMIT);
                                    current_limit.set(next);
                                },
                                if *loading.read() {
                                    "Loading…"
                                } else {
                                    "Load more"
                                }
                            }
                        }
                    }
                }
            }

            // Empty search state: Saved Searches shelf + quick operator guide
            if active_query_str.is_empty() && !draft_pending_debounce {
                div { class: "px-4 py-8 space-y-6 max-w-2xl mx-auto",
                    if !saved_searches.is_empty() {
                        section { class: "rounded-2xl bg-card border border-border/80 p-4 space-y-3",
                            div { class: "flex items-center justify-between gap-2",
                                div { class: "flex items-center gap-2",
                                    BookmarkIcon { class: "w-4 h-4 text-blue-500".to_string() }
                                    h2 { class: "text-sm font-semibold text-foreground",
                                        "Saved Searches"
                                    }
                                }
                                span { class: "text-[11px] text-muted-foreground",
                                    "Encrypted NIP-78 sync"
                                }
                            }
                            div { class: "divide-y divide-border/50",
                                for (idx, item) in saved_searches.iter().enumerate() {
                                    {
                                        let item_query = item.query.clone();
                                        let item_label = item.label.clone();
                                        let display_title = item_label
                                            .clone()
                                            .filter(|l| !l.trim().is_empty())
                                            .unwrap_or_else(|| item_query.clone());
                                        let is_renaming = *renaming_saved_idx.read() == Some(idx);
                                        let query_for_run = item_query.clone();
                                        let label_for_edit = item_label
                                            .clone()
                                            .unwrap_or_else(|| item_query.clone());
                                        rsx! {
                                            div {
                                                key: "shelf-saved-{idx}-{item_query}",
                                                class: "py-2 flex items-center gap-2",
                                                if is_renaming {
                                                    input {
                                                        r#type: "text",
                                                        aria_label: "Rename saved search",
                                                        value: "{rename_saved_draft}",
                                                        class: "flex-1 min-w-0 h-8 px-2.5 rounded-lg bg-muted/70 border border-border text-xs text-foreground",
                                                        oninput: move |e| rename_saved_draft.set(e.value()),
                                                        onkeydown: move |evt: KeyboardEvent| {
                                                            if evt.key() == Key::Enter {
                                                                evt.prevent_default();
                                                                let new_label = rename_saved_draft.peek().trim().to_string();
                                                                let mut next = SETTINGS.resolve().saved_searches().peek().clone();
                                                                if let Some(entry) = next.get_mut(idx) {
                                                                    entry.label = (!new_label.is_empty()).then_some(new_label);
                                                                }
                                                                renaming_saved_idx.set(None);
                                                                spawn(async move {
                                                                    settings_store::update_saved_searches(next).await;
                                                                });
                                                            } else if evt.key() == Key::Escape {
                                                                renaming_saved_idx.set(None);
                                                            }
                                                        },
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        aria_label: "Confirm rename",
                                                        class: "p-1.5 rounded-lg text-emerald-600 dark:text-emerald-400 hover:bg-accent cursor-pointer",
                                                        onclick: move |_| {
                                                            let new_label = rename_saved_draft.peek().trim().to_string();
                                                            let mut next = SETTINGS.resolve().saved_searches().peek().clone();
                                                            if let Some(entry) = next.get_mut(idx) {
                                                                entry.label = (!new_label.is_empty()).then_some(new_label);
                                                            }
                                                            renaming_saved_idx.set(None);
                                                            spawn(async move {
                                                                settings_store::update_saved_searches(next).await;
                                                            });
                                                        },
                                                        CheckIcon { class: "w-4 h-4".to_string() }
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        aria_label: "Cancel rename",
                                                        class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent cursor-pointer",
                                                        onclick: move |_| renaming_saved_idx.set(None),
                                                        XIcon { class: "w-4 h-4".to_string() }
                                                    }
                                                } else {
                                                    button {
                                                        r#type: "button",
                                                        class: "flex-1 min-w-0 text-left px-2 py-1 rounded-xl hover:bg-accent/60 transition cursor-pointer",
                                                        onclick: move |_| {
                                                            apply_query_immediate.call((query_for_run.clone(), true));
                                                        },
                                                        div { class: "text-sm font-medium text-foreground truncate",
                                                            "{display_title}"
                                                        }
                                                        if item_label.as_ref().is_some_and(|l| !l.trim().is_empty() && l != &item_query) {
                                                            div { class: "text-xs text-muted-foreground truncate",
                                                                "{item_query}"
                                                            }
                                                        }
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        aria_label: "Rename saved search",
                                                        class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer shrink-0",
                                                        onclick: move |_| {
                                                            rename_saved_draft.set(label_for_edit.clone());
                                                            renaming_saved_idx.set(Some(idx));
                                                        },
                                                        EditIcon { class: "w-3.5 h-3.5".to_string() }
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        aria_label: "Delete saved search",
                                                        class: "p-1.5 rounded-lg text-muted-foreground hover:text-destructive hover:bg-destructive/10 transition cursor-pointer shrink-0",
                                                        onclick: move |_| {
                                                            let mut next = SETTINGS.resolve().saved_searches().peek().clone();
                                                            if idx < next.len() {
                                                                next.remove(idx);
                                                                spawn(async move {
                                                                    settings_store::update_saved_searches(next).await;
                                                                });
                                                            }
                                                        },
                                                        TrashIcon { class: "w-3.5 h-3.5".to_string() }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    div { class: "flex flex-col items-center justify-center py-8 px-4 text-center",
                        div { class: "w-14 h-14 rounded-full nb-orb-surface text-blue-500 flex items-center justify-center mb-4",
                            SearchIcon { class: "w-6 h-6".to_string() }
                        }
                        h3 { class: "text-base font-semibold text-foreground mb-1", "Search Nostr" }
                        p { class: "text-sm text-muted-foreground max-w-md",
                            "Find posts, articles, events, photos, videos, hashtags, NIP-05 addresses, or paste any Nostr link."
                        }
                        div { class: "mt-4 flex flex-wrap justify-center gap-1.5 text-[11px] text-muted-foreground",
                            for example in [
                                "bitcoin OR lightning",
                                "kind:media since:7d",
                                "\"exact phrase\" -spam",
                                "site:example.com",
                                "label:rust",
                            ] {
                                {
                                    let ex = example.to_string();
                                    rsx! {
                                        button {
                                            key: "{example}",
                                            r#type: "button",
                                            class: "px-2.5 py-1 rounded-full bg-muted/70 border border-border/70 hover:bg-accent hover:text-foreground transition cursor-pointer",
                                            onclick: move |_| apply_query_immediate.call((ex.clone(), false)),
                                            "{example}"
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

fn render_people_results(profiles: &[ProfileSearchResult]) -> Element {
    let navigator = navigator();
    rsx! {
        div { class: "divide-y divide-border",
            for profile in profiles {
                {
                    let profile_clone = profile.clone();
                    let pubkey_hex = profile.pubkey.to_hex();
                    let display_name = profile.get_display_name();
                    let username = profile.get_username().filter(|u| u != &display_name);
                    let nip05 = profile.nip05.clone();
                    rsx! {
                        div {
                            key: "{pubkey_hex}",
                            role: "button",
                            tabindex: "0",
                            class: "w-full px-4 py-3 flex items-center gap-3 hover:bg-accent/50 cursor-pointer transition text-left",
                            onclick: move |_| {
                                let pk_hex = profile_clone.pubkey.to_hex();
                                search_history::add_profile(
                                    pk_hex.clone(),
                                    profile_clone.get_display_name(),
                                );
                                navigator.push(Route::AddressViewer {
                                    address: crate::utils::nips::nip19_urls::profile_route_id(&pk_hex),
                                });
                            },
                            UserAvatar {
                                picture: profile.picture.clone(),
                                name: display_name.clone(),
                                class: "w-11 h-11 rounded-full shrink-0".to_string(),
                                author_pubkey: Some(pubkey_hex.clone()),
                            }
                            div { class: "flex-1 min-w-0",
                                div { class: "font-semibold text-sm text-foreground flex items-center gap-1.5 min-w-0",
                                    span { class: "truncate", "{display_name}" }
                                    WotAuthorCue { author_pubkey: pubkey_hex.clone() }
                                }
                                if let Some(ref handle) = username {
                                    div { class: "text-xs text-muted-foreground truncate",
                                        "@{handle}"
                                    }
                                }
                                if let Some(ref addr) = nip05 {
                                    div { class: "mt-0.5 text-xs truncate",
                                        Nip05Badge {
                                            pubkey: pubkey_hex.clone(),
                                            nip05: addr.clone(),
                                            show_address: true,
                                        }
                                    }
                                }
                            }
                            if profile.is_contact {
                                span { class: "shrink-0 text-xs font-medium px-2.5 py-1 bg-blue-500/12 text-blue-600 dark:text-blue-400 rounded-full",
                                    "Following"
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
