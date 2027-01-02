use nostrblue_protocol::CompactSortExt;
use crate::components::icons::{Repeat2Icon, ZapIcon};
use crate::components::stories::StoryViewer;
use crate::components::viewers::profile::cards::{
    ProfilePacksTab, ProfilePhotoGridTile, ProfileRelaysTab, ProfileStoryFramesStrip,
    ProfileTabButton, UserBlockedProfileGuard, VertsVideoCard, ZapEntryCard,
};
use crate::components::viewers::profile::header::ProfileHeader;
use crate::components::viewers::profile::info_dialog::{ProfileDmDialog, ProfileInfoDialog};
use crate::components::viewers::profile::loader::{
    build_tab_filter, is_public_people_list, load_profile_active_stories, process_tab_events,
};
use crate::components::viewers::profile::tab_loader::{
    spawn_load_more_events, spawn_profile_metadata_load, spawn_profile_packs_load,
    spawn_profile_relays_load, spawn_profile_tab_load,
};
use crate::components::viewers::profile::trust_sheet::{ProfileTrustSheet, ReportUserModal};
use crate::components::viewers::profile::types::{
    dedupe_articles_by_address, default_tab_data_map, get_display_name, get_empty_state_message,
    render_empty_state_icon, ProfilePacksData, ProfileRelaysData, ProfileStoriesState, TabData,
};
use crate::components::viewers::profile::{MediaSubTab, ProfileTab, ZapSubTab};
use crate::components::{
    AddToPeopleListModal, ArticleCard, ArticleCardSkeleton, CardErrorBoundary, FollowersModal,
    FollowersTab, NoteCard, NoteCardSkeleton, PhotoCard, PinnedNotesCarousel, ProfileEditorModal,
    VideoCard, ZapModal,
};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::hooks::use_viewport_engagement::{
    spawn_coalesced_count_flush, use_viewport_engagement_observer,
};
use crate::hooks::{use_infinite_scroll_with_generation, use_mute_block_cache};
use crate::services::brainstorm::PubkeyStatsResponse;
use crate::services::{brainstorm, nip05, profile_stats};
use crate::stores::social::wot_store;
use crate::stores::{auth_store, nostr_client, packs_store, pinned_notes, profiles};
use crate::utils::article_meta::get_published_at;
use crate::utils::format::format_sats_compact;
use crate::utils::pagination::is_likely_future;
use crate::utils::repost::{extract_reposted_event, is_repost, repost_original_ref};
use dioxus::prelude::*;
use nostr::event::{Event as NostrEvent, EventId};
use nostr::nips::nip19::ToBech32;
use nostr_sdk::prelude::*;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// Resolved originals for e-tag-only NIP-18 reposts (empty `content`; the
/// `e` tag is the authoritative reference) on the visited profile.
static REPOST_ORIGINALS: crate::stores::entity_store::GlobalEntityStore<EventId, NostrEvent> =
    Global::new(|| crate::stores::entity_store::EntityMap::new(500));

/// Clear cached hydrated repost originals (e.g., on logout).
pub fn clear_repost_originals() {
    use crate::stores::entity_store::EntityStoreExt;
    if dioxus::core::Runtime::try_current().is_some() {
        REPOST_ORIGINALS.resolve().clear_entries();
    }
}

#[cfg(test)]
pub(crate) mod account_reset_test_hooks {
    use super::*;
    use crate::stores::entity_store::EntityStoreExt;
    use nostr::event::FinalizeEvent;

    pub(crate) fn seed() {
        let keys = nostr::key::Keys::generate();
        let note = nostr::event::EventBuilder::new(nostr::event::Kind::TextNote, "repost orig")
            .finalize(&keys)
            .unwrap();
        REPOST_ORIGINALS
            .resolve()
            .insert_entry(EventId::from_slice(&[0xAB; 32]).unwrap(), note);
    }

    pub(crate) fn is_cleared() -> bool {
        REPOST_ORIGINALS.resolve().snapshot_entries().is_empty()
    }
}

/// Hydrate the originals of a page's e-tag-only reposts in the background and
/// fill [`REPOST_ORIGINALS`].
pub(crate) fn spawn_profile_repost_hydration(events: &[NostrEvent]) {
    use crate::stores::entity_store::EntityStoreExt;
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let candidates: Vec<NostrEvent> = {
        let store = REPOST_ORIGINALS.resolve();
        crate::feeds::repost_hydration::select_hydration_candidates(events)
            .into_iter()
            .filter(|repost| store.peek_entry(&repost.id).is_none())
            .collect()
    };
    if candidates.is_empty() {
        return;
    }
    crate::platform::spawn::spawn_forever_catch_unwind("profile_repost_hydration", async move {
        let pairs = crate::feeds::repost_hydration::hydrate_repost_pairs(candidates).await;
        if pairs.is_empty() {
            return;
        }
        let store = REPOST_ORIGINALS.resolve();
        for (repost, original) in pairs {
            store.insert_entry(repost.id, original);
        }
    });
}

#[component]
pub fn ProfileViewer(
    pubkey: String,
    #[props(default = Vec::new())] relay_hints: Vec<String>,
) -> Element {
    // Normalize `npub1…` / `nprofile1…` / hex to canonical 64-char hex once.
    let parsed_pubkey = crate::utils::nips::nip19::parse_pubkey(&pubkey);
    let pubkey_hex = parsed_pubkey
        .map(|pk| pk.to_hex())
        .unwrap_or_else(|| pubkey.clone());

    let mut profile_data = use_signal(|| None::<nostr::nips::nip01::Metadata>);
    let mut profile_emojis = use_signal(HashMap::<String, String>::new);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let mut metadata_error = use_signal(|| None::<String>);
    let mut retry_count = use_signal(|| 0u32);
    let mut active_tab = use_signal(|| ProfileTab::Posts);
    let mut tab_data = use_signal(default_tab_data_map);
    let mut loading_events = use_signal(|| false);
    let mut current_tab_has_more = use_signal(|| true);
    let mut follows_you = use_signal(|| false);
    let mut following_count = use_signal(|| 0usize);
    let mut followers_count = use_signal(|| 0usize);
    let mut post_count = use_signal(|| 0usize);

    // Lazy modal state signals
    let show_profile_modal = use_signal(|| false);
    let show_dm_dialog = use_signal(|| false);
    let show_info_dialog = use_signal(|| false);
    let mut show_zap_modal = use_signal(|| false);
    let mut zap_initial_asset =
        use_signal(|| None::<crate::services::payments::asset::PaymentAsset>);
    let mut show_add_to_list_modal = use_signal(|| false);
    let show_followers_modal = use_signal(|| false);
    let followers_modal_tab = use_signal(|| FollowersTab::Following);
    let followers_modal_wot_only = use_signal(|| false);
    let show_trust_sheet = use_signal(|| false);
    let show_report_modal = use_signal(|| false);
    let mut story_viewer_start = use_signal(|| None::<Option<usize>>);
    let mut show_blocked_override = use_signal(|| false);

    // Auxiliary per-profile data
    let mut pinned_events = use_signal(Vec::<NostrEvent>::new);
    let mut user_write_relays = use_signal(Vec::<String>::new);
    let mut retained_profile_relays = use_signal(Vec::<String>::new);
    let mut stories_state = use_signal(ProfileStoriesState::default);
    let mut relays_data = use_signal(ProfileRelaysData::default);
    let mut packs_data = use_signal(ProfilePacksData::default);
    let mut ore_stats = use_signal(|| None::<PubkeyStatsResponse>);
    let mut has_code_events = use_signal(|| false);
    let mut has_wiki_events = use_signal(|| false);
    let mut has_packs_or_lists = use_signal(|| false);
    let mut has_site_events = use_signal(|| false);

    let request_id = use_stale_guard();
    let mut current_pubkey = use_signal(|| pubkey_hex.clone());
    let feed_reset_generation = use_stale_guard();

    // Shared viewport-driven engagement count flushing (zero per-card fetch storms).
    let pending_count_flush = use_signal(Vec::<EventId>::new);
    let count_flush_nonce = use_stale_guard();
    let profile_list_id = use_hook(|| format!("nb-profile-list-{}", uuid::Uuid::new_v4()));

    use_viewport_engagement_observer(
        Some(profile_list_id.clone()),
        pending_count_flush,
        count_flush_nonce,
    );
    use_effect(move || {
        let nonce = count_flush_nonce.track();
        spawn_coalesced_count_flush(nonce, count_flush_nonce, pending_count_flush, 20);
    });

    // Record supplementary `nprofile` relay hints behind NIP-65 whenever supplied.
    {
        let pk_hints = pubkey_hex.clone();
        let hints_val = relay_hints.clone();
        use_effect(use_reactive((&pk_hints, &hints_val), move |(pk, hints)| {
            if !hints.is_empty() {
                crate::stores::relay::coverage::record_relay_hints(&pk, &hints);
            }
        }));
    }

    // Subscribe O(1) to live profile cache updates so `ProfileEditorModal` saves
    // reflect immediately without a reload.
    let live_cached_profile = profiles::get_profile_tracked(&pubkey_hex);
    use_effect(use_reactive(&live_cached_profile, move |maybe_meta| {
        if let Some(meta) = maybe_meta {
            profile_data.set(Some(meta));
            loading.set(false);
        }
    }));

    // Clean up any ephemeral GOSSIP relays retained for this profile on unmount.
    use_drop(move || {
        request_id.bump();
        let to_remove: Vec<String> = retained_profile_relays.write().drain(..).collect();
        if !to_remove.is_empty() {
            crate::platform::spawn::spawn_forever_catch_unwind(
                "profile_relays_unmount",
                async move {
                    if let Some(client) = nostr_client::get_client() {
                        for url in to_remove {
                            let _ = client.remove_relay(url.as_str()).force().await;
                        }
                    }
                },
            );
        }
    });

    use_effect(move || {
        let _ = *active_tab.read();
        feed_reset_generation.bump();
    });

    let (cached_muted_posts, cached_blocked_users, cached_muted_words) = use_mute_block_cache();
    let is_blocked = cached_blocked_users
        .read()
        .as_ref()
        .is_some_and(|set| set.contains(&pubkey_hex));

    let auth = auth_store::AUTH_STATE.read();
    let is_authenticated = auth.is_authenticated;
    let is_own_profile = auth
        .pubkey
        .as_ref()
        .and_then(|pk| crate::utils::nips::nip19::parse_pubkey(pk))
        .and_then(|user_pk| parsed_pubkey.map(|profile_pk| user_pk == profile_pk))
        .unwrap_or(false);

    // Reset per-profile state when navigating between profiles.
    use_effect(use_reactive(&pubkey_hex, move |new_pk_hex| {
        request_id.bump();
        current_pubkey.set(new_pk_hex);
        profile_data.set(None);
        profile_emojis.set(HashMap::new());
        loading.set(true);
        error.set(None);
        metadata_error.set(None);
        retry_count.set(0);
        active_tab.set(ProfileTab::Posts);
        tab_data.set(default_tab_data_map());
        {
            use crate::stores::entity_store::EntityStoreExt;
            REPOST_ORIGINALS.resolve().clear_entries();
        }
        loading_events.set(false);
        current_tab_has_more.set(true);
        feed_reset_generation.bump();
        follows_you.set(false);
        following_count.set(0);
        followers_count.set(0);
        post_count.set(0);
        pinned_events.set(Vec::new());
        user_write_relays.set(Vec::new());
        stories_state.set(ProfileStoriesState::default());
        relays_data.set(ProfileRelaysData::default());
        packs_data.set(ProfilePacksData::default());
        ore_stats.set(None);
        has_code_events.set(false);
        has_wiki_events.set(false);
        has_packs_or_lists.set(false);
        has_site_events.set(false);
        show_blocked_override.set(false);
        story_viewer_start.set(None);

        let prev_relays: Vec<String> = retained_profile_relays.write().drain(..).collect();
        if !prev_relays.is_empty() {
            crate::platform::spawn::spawn_forever_catch_unwind(
                "profile_relays_switch",
                async move {
                    if let Some(client) = nostr_client::get_client() {
                        for url in prev_relays {
                            let _ = client.remove_relay(url.as_str()).force().await;
                        }
                    }
                },
            );
        }
    }));

    // Retain the profile author's NIP-65 write relays in the pool (GOSSIP-only)
    // while viewing this profile so live-tail subscriptions reach them.
    use_effect(move || {
        let relays = user_write_relays.read().clone();
        if relays.is_empty() || !*nostr_client::CLIENT_INITIALIZED.read() {
            return;
        }
        let current_id = request_id.current();
        let rid = request_id;
        spawn(async move {
            let Some(client) = nostr_client::get_client() else {
                return;
            };
            let members: HashSet<nostr::types::url::RelayUrl> =
                client.relays().all().await.into_keys().collect();
            let diff = crate::stores::relay::room_relays::diff_pool_membership(&relays, &members);
            let mut newly_added = Vec::new();
            for url in &diff.to_add {
                if let Ok(true) = client
                    .add_relay(url.clone())
                    .capabilities(nostr_sdk::relay::RelayCapabilities::GOSSIP)
                    .await
                {
                    newly_added.push(url.to_string());
                }
            }
            for url in &diff.targets {
                let _ = client.connect_relay(url.clone()).await;
            }
            if rid.current() != current_id {
                for url in newly_added {
                    let _ = client.remove_relay(url.as_str()).force().await;
                }
                return;
            }
            if !newly_added.is_empty() {
                let mut guard = retained_profile_relays.write();
                for url in newly_added {
                    if !guard.contains(&url) {
                        guard.push(url);
                    }
                }
            }
        });
    });

    // Single shared 24h author-stories fetch (powers Living Avatar StoryRing + Photos Strip).
    use_effect(use_reactive(
        (
            &pubkey_hex,
            &*nostr_client::CLIENT_INITIALIZED.read(),
            &*retry_count.read(),
        ),
        move |(pk_hex, client_initialized, _retry)| {
            if !client_initialized {
                return;
            }
            let Some(author_pk) = crate::utils::nips::nip19::parse_pubkey(&pk_hex) else {
                return;
            };
            let current_id = request_id.current();
            let rid = request_id;
            spawn(async move {
                let group = load_profile_active_stories(author_pk).await;
                if rid.current() == current_id {
                    stories_state.set(ProfileStoriesState {
                        group,
                        loaded: true,
                    });
                }
            });
        },
    ));

    // Batched DB-first + single `limit(1)` existence probe for Code (30617/1337),
    // Wiki (30818), Follow Packs (39089), and public People Lists (30000).
    use_effect(use_reactive(
        (&pubkey_hex, &*nostr_client::CLIENT_INITIALIZED.read()),
        move |(pk_hex, client_initialized)| {
            if !client_initialized {
                return;
            }
            let Some(author_pk) = crate::utils::nips::nip19::parse_pubkey(&pk_hex) else {
                return;
            };
            let current_id = request_id.current();
            let rid = request_id;
            spawn(async move {
                let Some(client) = nostr_client::get_client() else {
                    return;
                };
                let db = client.database();
                #[cfg(feature = "code_hosting")]
                let code_filter = Filter::new()
                    .author(author_pk)
                    .kinds([Kind::Custom(30617), Kind::Custom(1337)])
                    .limit(1);
                let wiki_filter = Filter::new()
                    .author(author_pk)
                    .kind(Kind::Custom(30818))
                    .limit(1);
                let packs_filter = Filter::new()
                    .author(author_pk)
                    .kind(Kind::Custom(packs_store::STARTER_PACK_KIND))
                    .limit(1);
                let lists_filter = Filter::new()
                    .author(author_pk)
                    .kind(Kind::FollowSet)
                    .limit(3);
                let sites_filter = Filter::new()
                    .author(author_pk)
                    .kinds(
                        nostrblue_protocol::nsite::DISCOVERABLE_SITE_KINDS
                            .iter()
                            .copied()
                            .map(Kind::from)
                            .collect::<Vec<_>>(),
                    )
                    .limit(1);

                #[cfg(feature = "code_hosting")]
                let mut found_code = db
                    .query(code_filter.clone())
                    .await
                    .map(|evs| !evs.is_empty())
                    .unwrap_or(false);
                #[cfg(not(feature = "code_hosting"))]
                let found_code = false;

                let mut found_wiki = db
                    .query(wiki_filter.clone())
                    .await
                    .map(|evs| !evs.is_empty())
                    .unwrap_or(false);
                let mut found_packs = db
                    .query(packs_filter.clone())
                    .await
                    .map(|evs| {
                        evs.iter()
                            .filter_map(packs_store::StarterPack::from_event)
                            .any(|p| !p.members.is_empty())
                    })
                    .unwrap_or(false)
                    || db
                        .query(lists_filter.clone())
                        .await
                        .map(|evs| evs.iter().any(is_public_people_list))
                        .unwrap_or(false);

                let mut found_sites = db
                    .query(sites_filter.clone())
                    .await
                    .map(|evs| !evs.is_empty())
                    .unwrap_or(false);

                if rid.current() != current_id {
                    return;
                }
                if found_code {
                    has_code_events.set(true);
                }
                if found_wiki {
                    has_wiki_events.set(true);
                }
                if found_packs {
                    has_packs_or_lists.set(true);
                }
                if found_sites {
                    has_site_events.set(true);
                }

                let mut relay_filters = Vec::new();
                #[cfg(feature = "code_hosting")]
                if !found_code {
                    relay_filters.push(code_filter);
                }
                if !found_wiki {
                    relay_filters.push(wiki_filter);
                }
                if !found_packs {
                    relay_filters.push(packs_filter);
                    relay_filters.push(lists_filter);
                }
                if !found_sites {
                    relay_filters.push(sites_filter);
                }
                if relay_filters.is_empty() {
                    return;
                }
                if let Ok(events) = nostr_client::fetch_with_client(
                    &client,
                    nostr_client::FetchTarget::Auto(relay_filters),
                    nostr_client::FetchProfile::Fast,
                )
                .await
                {
                    if rid.current() != current_id {
                        return;
                    }
                    for ev in &events {
                        let k = ev.kind.as_u16();
                        #[cfg(feature = "code_hosting")]
                        if k == 30617 || k == 1337 {
                            found_code = true;
                        }
                        if k == 30818 {
                            found_wiki = true;
                        }
                        if k == packs_store::STARTER_PACK_KIND
                            && packs_store::StarterPack::from_event(ev)
                                .is_some_and(|p| !p.members.is_empty())
                        {
                            found_packs = true;
                        }
                        if is_public_people_list(ev) {
                            found_packs = true;
                        }
                        if nostrblue_protocol::nsite::is_site_or_napplet_kind(k) {
                            found_sites = true;
                        }
                    }
                    if found_code {
                        has_code_events.set(true);
                    }
                    if found_wiki {
                        has_wiki_events.set(true);
                    }
                    if found_packs {
                        has_packs_or_lists.set(true);
                    }
                    if found_sites {
                        has_site_events.set(true);
                    }
                }
            });
        },
    ));

    // Pinned notes loader.
    use_effect(use_reactive(
        (
            &pubkey_hex,
            &*nostr_client::CLIENT_INITIALIZED.read(),
            &*nostr_client::HAS_SIGNER.read(),
        ),
        move |(pk_hex, client_initialized, has_signer)| {
            if !client_initialized || (auth_store::is_authenticated() && !has_signer) {
                return;
            }
            let current_id = request_id.current();
            let rid = request_id;
            spawn(async move {
                match pinned_notes::fetch_pinned_notes_for_user(&pk_hex).await {
                    Ok((pin_ids, events)) => {
                        if rid.current() != current_id {
                            return;
                        }
                        let mut sorted_events = Vec::new();
                        for pin_id in pin_ids {
                            if let Some(event) = events.iter().find(|e| e.id.to_hex() == pin_id) {
                                sorted_events.push(event.clone());
                            }
                        }
                        pinned_events.set(sorted_events);
                    }
                    Err(e) => {
                        if rid.current() == current_id {
                            log::warn!("Failed to fetch pinned notes: {}", e);
                            pinned_events.set(Vec::new());
                        }
                    }
                }
            });
        },
    ));

    // Profile metadata + NIP-30 bio custom emojis loader.
    use_effect(use_reactive(
        (
            &pubkey_hex,
            &*nostr_client::CLIENT_INITIALIZED.read(),
            &*retry_count.read(),
            &*nostr_client::HAS_SIGNER.read(),
        ),
        move |(pk_hex, client_initialized, _retry, has_signer)| {
            if !client_initialized || (auth_store::is_authenticated() && !has_signer) {
                return;
            }
            spawn_profile_metadata_load(
                pk_hex,
                request_id,
                profile_data,
                profile_emojis,
                loading,
                error,
                metadata_error,
                user_write_relays,
            );
        },
    ));

    // Active tab loader (routes Relays / Packs to dedicated loaders, others to DB+stream).
    use_effect(use_reactive(
        (
            &pubkey_hex,
            &*active_tab.read(),
            &*nostr_client::CLIENT_INITIALIZED.read(),
            &*nostr_client::HAS_SIGNER.read(),
            &*retry_count.read(),
        ),
        move |(pk_hex, tab, client_initialized, has_signer, _retry)| {
            if !client_initialized || (auth_store::is_authenticated() && !has_signer) {
                return;
            }
            match tab {
                ProfileTab::Relays => {
                    current_tab_has_more.set(false);
                    spawn_profile_relays_load(pk_hex, request_id, relays_data);
                }
                ProfileTab::Packs => {
                    current_tab_has_more.set(false);
                    spawn_profile_packs_load(pk_hex, request_id, packs_data);
                }
                _ => {
                    spawn_profile_tab_load(
                        pk_hex,
                        tab,
                        active_tab,
                        request_id,
                        tab_data,
                        loading_events,
                        current_tab_has_more,
                        post_count,
                        user_write_relays,
                    );
                }
            }
        },
    ));

    // Contacts, stats, on-demand NIP-85 Kind-30382 assertion, and optional ORE fallback.
    use_effect(use_reactive(
        (&pubkey_hex, &*nostr_client::CLIENT_INITIALIZED.read()),
        move |(hex_pubkey, client_initialized)| {
            if !client_initialized {
                return;
            }
            let is_auth = auth_store::is_authenticated();
            let my_pubkey = auth_store::get_pubkey();
            let current_id = request_id.current();
            let rid = request_id;
            let hex_for_contacts = hex_pubkey.clone();
            let hex_for_stats = hex_pubkey.clone();
            let hex_for_wot = hex_pubkey.clone();

            spawn(async move {
                if let Ok(contacts) = nostr_client::fetch_contacts(hex_for_contacts).await {
                    if rid.current() != current_id {
                        return;
                    }
                    following_count.set(contacts.len());
                    if is_auth
                        && let Some(ref my_pk) = my_pubkey
                        && let Ok(pk) = PublicKey::parse(my_pk)
                    {
                        follows_you.set(contacts.contains(&pk.to_hex()));
                    }
                }
            });
            spawn(async move {
                if let Ok(stats) = profile_stats::fetch_profile_stats(&hex_for_stats).await {
                    if rid.current() != current_id {
                        return;
                    }
                    if let Some(count) = stats.followers_pubkey_count {
                        followers_count.set(count as usize);
                    }
                }
            });
            // On-demand NIP-85 Kind 30382 assertion + opt-in ORE stats fallback.
            spawn(async move {
                let nip85_summary =
                    wot_store::fetch_user_assertion_for_pubkey(hex_for_wot.clone()).await;
                if rid.current() != current_id {
                    return;
                }
                if nip85_summary.is_none()
                    && crate::services::search::brainstorm_observer::is_brainstorm_wot_enabled()
                {
                    let mode =
                        crate::services::search::brainstorm_observer::resolve_effective_observer(
                            false,
                        )
                        .await;
                    if let Ok(outcome) =
                        brainstorm::pubkey_stats(&hex_for_wot, mode.ore_pov(), false).await
                        && rid.current() == current_id
                    {
                        ore_stats.set(Some(outcome.data));
                    }
                }
            });
        },
    ));

    // Live-tail subscription for newly published events on simple tabs.
    {
        let live_tab = active_tab.read().clone();
        let pinned_since = crate::hooks::use_pinned_since((pubkey_hex.clone(), live_tab.clone()));
        let live_td = tab_data.read();
        let live_loaded = live_td.get(&live_tab).map(|d| d.loaded).unwrap_or(false);
        drop(live_td);
        let is_simple_tab = !matches!(
            live_tab,
            ProfileTab::Likes
                | ProfileTab::Zaps(_)
                | ProfileTab::Mutual
                | ProfileTab::Packs
                | ProfileTab::Relays
        );
        let live_filter: Option<Filter> =
            if live_loaded && *nostr_client::CLIENT_INITIALIZED.read() && is_simple_tab {
                parsed_pubkey
                    .map(|pk| build_tab_filter(pk, &live_tab, None, 10).since(pinned_since))
            } else {
                None
            };
        let live_relays = if live_filter.is_some() {
            user_write_relays.read().clone()
        } else {
            Vec::new()
        };
        let mut td_live = tab_data;
        let tab_live = live_tab;
        let mut pc_live = post_count;
        crate::hooks::use_relay_subscription_to(
            live_filter,
            None,
            live_relays,
            move |event: &NostrEvent| {
                if is_likely_future(event.created_at) {
                    return;
                }
                spawn_profile_repost_hydration(std::slice::from_ref(event));
                let processed = process_tab_events(vec![event.clone()], &tab_live);
                if processed.is_empty() {
                    return;
                }
                let mut data_map = td_live.read().clone();
                let existing = data_map.get(&tab_live).cloned().unwrap_or_default();
                let existing_ids: HashSet<_> = existing.events.iter().map(|e| e.id).collect();
                let new: Vec<_> = processed
                    .into_iter()
                    .filter(|e| !existing_ids.contains(&e.id))
                    .collect();
                if new.is_empty() {
                    return;
                }
                let mut merged = existing.events.to_vec();
                merged.extend(new);
                if matches!(tab_live, ProfileTab::Articles) {
                    merged = dedupe_articles_by_address(merged);
                    merged.sort_compact_by_key(|e| std::cmp::Reverse(get_published_at(e)));
                } else if matches!(tab_live, ProfileTab::Events) {
                    merged = dedupe_articles_by_address(merged);
                    crate::stores::calendar_store::cache_calendar_events(&merged);
                    merged.sort_compact_by_key(|e| std::cmp::Reverse(e.created_at));
                } else {
                    merged.sort_compact_by_key(|e| std::cmp::Reverse(e.created_at));
                }
                let merged_len = merged.len();
                data_map.insert(
                    tab_live.clone(),
                    TabData {
                        events: Rc::new(merged),
                        reaction_times: existing.reaction_times,
                        oldest_timestamp: existing.oldest_timestamp,
                        has_more: existing.has_more,
                        loaded: true,
                    },
                );
                td_live.set(data_map);
                if matches!(tab_live, ProfileTab::Posts) {
                    pc_live.set(merged_len);
                }
            },
        );
    }

    let load_more = move || {
        let tab = active_tab.read().clone();
        if matches!(tab, ProfileTab::Relays | ProfileTab::Packs) {
            return;
        }
        let (has_more, until) = {
            let data = tab_data.read();
            data.get(&tab)
                .map(|tab_state| (tab_state.has_more, tab_state.oldest_timestamp))
                .unwrap_or((false, None))
        };
        if *loading_events.read() || !has_more {
            return;
        }
        let pubkey_str = current_pubkey.read().clone();
        spawn_load_more_events(
            pubkey_str,
            tab,
            active_tab,
            until,
            request_id,
            tab_data,
            loading_events,
            current_tab_has_more,
            post_count,
        );
    };

    let sentinel_id = use_infinite_scroll_with_generation(
        load_more,
        current_tab_has_more,
        loading_events,
        feed_reset_generation,
    );

    // Kick off NIP-05 verification when metadata arrives.
    use_effect(move || {
        let active_pk = current_pubkey.read().clone();
        if let Some(metadata) = profile_data.read().as_ref()
            && let Some(nip05_str) = &metadata.nip05
            && !nip05_str.trim().is_empty()
        {
            nip05::verify_nip05(&active_pk, nip05_str);
        }
    });

    // Compute latest activity timestamp from loaded Posts / Replies.
    let last_active_at = {
        let td = tab_data.read();
        let posts_ts = td
            .get(&ProfileTab::Posts)
            .and_then(|d| d.events.first())
            .map(|e| e.created_at);
        let replies_ts = td
            .get(&ProfileTab::Replies)
            .and_then(|d| d.events.first())
            .map(|e| e.created_at);
        match (posts_ts, replies_ts) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    };

    let display_name_for_modals = profile_data
        .read()
        .as_ref()
        .map(|m| get_display_name(m, &pubkey_hex))
        .unwrap_or_else(|| crate::utils::format::format_npub_short(&pubkey_hex));

    let active_tab_snapshot = active_tab.read().clone();
    let (current_events_rc, current_has_more, tab_loaded) = {
        let td = tab_data.read();
        td.get(&active_tab_snapshot)
            .map(|d| (Rc::clone(&d.events), d.has_more, d.loaded))
            .unwrap_or_else(|| (Rc::new(Vec::new()), false, false))
    };

    let handle_open_stories = use_callback(move |start_idx: Option<usize>| {
        if stories_state
            .peek()
            .group
            .as_ref()
            .is_some_and(|g| !g.stories.is_empty())
        {
            *crate::stores::back_navigation::STORY_VIEWER_OPEN.write() = true;
            story_viewer_start.set(Some(start_idx));
        }
    });

    let handle_refresh = move |()| {
        request_id.bump();
        tab_data.set(default_tab_data_map());
        relays_data.set(ProfileRelaysData::default());
        packs_data.set(ProfilePacksData::default());
        retry_count += 1;
    };

    rsx! {
        div { class: "min-h-screen",
            ProfileHeader {
                pubkey_hex: pubkey_hex.clone(),
                is_own_profile,
                is_authenticated,
                is_blocked,
                profile_data,
                profile_emojis,
                stories_state,
                metadata_error,
                active_tab,
                post_count,
                last_active_at,
                follows_you,
                following_count,
                followers_count,
                show_profile_modal,
                show_dm_dialog,
                show_info_dialog,
                show_zap_modal,
                zap_initial_asset,
                show_add_to_list_modal,
                show_followers_modal,
                followers_modal_tab,
                followers_modal_wot_only,
                show_trust_sheet,
                show_report_modal,
                has_code_events,
                has_wiki_events,
                on_open_stories: move |idx| handle_open_stories.call(idx),
                on_refresh: handle_refresh,
            }

            // Sticky Tab Bar (exact offset matching 52px ProfileTopBar + safe area)
            div { class: "border-b border-border sticky top-[calc(var(--safe-area-top)+52px)] lg:top-[52px] bg-background/90 backdrop-blur-md z-10",
                div { class: "flex overflow-x-auto scrollbar-hide px-1",
                    ProfileTabButton {
                        label: "Posts",
                        active: matches!(active_tab_snapshot, ProfileTab::Posts),
                        onclick: move |_| active_tab.set(ProfileTab::Posts),
                    }
                    ProfileTabButton {
                        label: "Replies",
                        active: matches!(active_tab_snapshot, ProfileTab::Replies),
                        onclick: move |_| active_tab.set(ProfileTab::Replies),
                    }
                    if is_authenticated && !is_own_profile {
                        ProfileTabButton {
                            label: "Mutual",
                            active: matches!(active_tab_snapshot, ProfileTab::Mutual),
                            onclick: move |_| active_tab.set(ProfileTab::Mutual),
                        }
                    }
                    ProfileTabButton {
                        label: "Articles",
                        active: matches!(active_tab_snapshot, ProfileTab::Articles),
                        onclick: move |_| active_tab.set(ProfileTab::Articles),
                    }
                    ProfileTabButton {
                        label: "Media",
                        active: matches!(active_tab_snapshot, ProfileTab::Media(_)),
                        onclick: move |_| active_tab.set(ProfileTab::Media(MediaSubTab::Photos)),
                    }
                    ProfileTabButton {
                        label: "Events",
                        active: matches!(active_tab_snapshot, ProfileTab::Events),
                        onclick: move |_| active_tab.set(ProfileTab::Events),
                    }
                    ProfileTabButton {
                        label: "Likes",
                        active: matches!(active_tab_snapshot, ProfileTab::Likes),
                        onclick: move |_| active_tab.set(ProfileTab::Likes),
                    }
                    ProfileTabButton {
                        label: "Zaps",
                        active: matches!(active_tab_snapshot, ProfileTab::Zaps(_)),
                        onclick: move |_| active_tab.set(ProfileTab::Zaps(ZapSubTab::Received)),
                    }
                    if *has_site_events.read() || is_own_profile {
                        ProfileTabButton {
                            label: "Sites",
                            active: matches!(active_tab_snapshot, ProfileTab::Sites),
                            onclick: move |_| active_tab.set(ProfileTab::Sites),
                        }
                    }
                    if *has_packs_or_lists.read() {
                        ProfileTabButton {
                            label: "Packs & Lists",
                            active: matches!(active_tab_snapshot, ProfileTab::Packs),
                            onclick: move |_| active_tab.set(ProfileTab::Packs),
                        }
                    }
                    ProfileTabButton {
                        label: "Relays",
                        active: matches!(active_tab_snapshot, ProfileTab::Relays),
                        onclick: move |_| active_tab.set(ProfileTab::Relays),
                    }
                }
                if matches!(active_tab_snapshot, ProfileTab::Media(_)) {
                    div { class: "flex gap-1.5 px-4 py-2 border-t border-border/50 bg-muted/20",
                        button {
                            r#type: "button",
                            class: if matches!(active_tab_snapshot, ProfileTab::Media(MediaSubTab::Photos)) {
                                "px-3.5 py-1 rounded-full text-xs font-semibold bg-primary/15 text-primary transition cursor-pointer"
                            } else {
                                "px-3.5 py-1 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer"
                            },
                            onclick: move |_| active_tab.set(ProfileTab::Media(MediaSubTab::Photos)),
                            "Photos"
                        }
                        button {
                            r#type: "button",
                            class: if matches!(active_tab_snapshot, ProfileTab::Media(MediaSubTab::Videos)) {
                                "px-3.5 py-1 rounded-full text-xs font-semibold bg-primary/15 text-primary transition cursor-pointer"
                            } else {
                                "px-3.5 py-1 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer"
                            },
                            onclick: move |_| active_tab.set(ProfileTab::Media(MediaSubTab::Videos)),
                            "Videos"
                        }
                        button {
                            r#type: "button",
                            class: if matches!(active_tab_snapshot, ProfileTab::Media(MediaSubTab::Verts)) {
                                "px-3.5 py-1 rounded-full text-xs font-semibold bg-primary/15 text-primary transition cursor-pointer"
                            } else {
                                "px-3.5 py-1 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer"
                            },
                            onclick: move |_| active_tab.set(ProfileTab::Media(MediaSubTab::Verts)),
                            "Verts"
                        }
                    }
                }
                if matches!(active_tab_snapshot, ProfileTab::Zaps(_)) {
                    div { class: "flex gap-1.5 px-4 py-2 border-t border-border/50 bg-muted/20",
                        button {
                            r#type: "button",
                            class: if matches!(active_tab_snapshot, ProfileTab::Zaps(ZapSubTab::Received)) {
                                "px-3.5 py-1 rounded-full text-xs font-semibold bg-primary/15 text-primary transition cursor-pointer"
                            } else {
                                "px-3.5 py-1 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer"
                            },
                            onclick: move |_| active_tab.set(ProfileTab::Zaps(ZapSubTab::Received)),
                            "Received"
                        }
                        button {
                            r#type: "button",
                            class: if matches!(active_tab_snapshot, ProfileTab::Zaps(ZapSubTab::Sent)) {
                                "px-3.5 py-1 rounded-full text-xs font-semibold bg-primary/15 text-primary transition cursor-pointer"
                            } else {
                                "px-3.5 py-1 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer"
                            },
                            onclick: move |_| active_tab.set(ProfileTab::Zaps(ZapSubTab::Sent)),
                            "Sent"
                        }
                    }
                }
            }

            // Tab Body
            div {
                if matches!(active_tab_snapshot, ProfileTab::Relays) {
                    ProfileRelaysTab { data: relays_data.read().clone() }
                } else if matches!(active_tab_snapshot, ProfileTab::Packs) {
                    ProfilePacksTab { data: packs_data.read().clone() }
                } else if is_blocked
                    && !*show_blocked_override.read()
                    && matches!(active_tab_snapshot, ProfileTab::Posts | ProfileTab::Replies)
                {
                    UserBlockedProfileGuard {
                        pubkey_hex: pubkey_hex.clone(),
                        display_name: display_name_for_modals.clone(),
                        on_reveal: move |_| show_blocked_override.set(true),
                    }
                } else {
                    // Pinned notes carousel on Posts
                    if matches!(active_tab_snapshot, ProfileTab::Posts) && !pinned_events.read().is_empty() {
                        div { class: "border-b border-border py-3",
                            h3 { class: "px-4 text-xs font-semibold uppercase tracking-wider text-muted-foreground mb-2",
                                "Pinned"
                            }
                            PinnedNotesCarousel { events: pinned_events.read().clone() }
                        }
                    }

                    // Active 24h Story Frames strip at the top of Media → Photos
                    if matches!(active_tab_snapshot, ProfileTab::Media(MediaSubTab::Photos)) {
                        ProfileStoryFramesStrip {
                            story_group: stories_state.read().group.clone(),
                            is_own_profile,
                            on_open_story: move |idx| handle_open_stories.call(Some(idx)),
                        }
                    }

                    // Verified total sats summary pill on Zaps tab
                    if let ProfileTab::Zaps(ref sub) = active_tab_snapshot
                        && let Some(pk) = parsed_pubkey
                        && !current_events_rc.is_empty()
                    {
                        {
                            let total_sats: u64 = current_events_rc
                                .iter()
                                .filter_map(|ev| match sub {
                                    ZapSubTab::Received => {
                                        crate::services::aggregation::verified_zap_for_profile(ev, &pk)
                                            .map(|z| z.amount_sats())
                                    }
                                    ZapSubTab::Sent => {
                                        crate::services::aggregation::verified_zap_sent_by(ev, &pk)
                                            .map(|z| z.amount_sats())
                                    }
                                })
                                .sum();
                            if total_sats > 0 {
                                rsx! {
                                    div { class: "px-4 py-2.5 border-b border-border/70 bg-amber-500/5 flex items-center justify-between text-xs",
                                        span { class: "text-muted-foreground font-medium",
                                            match sub {
                                                ZapSubTab::Received => "Verified received (loaded)",
                                                ZapSubTab::Sent => "Verified sent (loaded)",
                                            }
                                        }
                                        span { class: "inline-flex items-center gap-1 px-2.5 py-0.5 rounded-full bg-amber-500/15 text-amber-600 dark:text-amber-400 font-bold",
                                            ZapIcon { class: "w-3.5 h-3.5".to_string() }
                                            span { "{format_sats_compact(total_sats)} sats" }
                                        }
                                    }
                                }
                            } else {
                                rsx! {}
                            }
                        }
                    }

                    // Main list / skeleton / empty state
                    if (!tab_loaded && current_events_rc.is_empty())
                        || (*loading_events.read() && current_events_rc.is_empty())
                    {
                        ProfileTabSkeleton { tab: active_tab_snapshot.clone() }
                    } else if !current_events_rc.is_empty() {
                        ProfileFeedList {
                            list_id: profile_list_id.clone(),
                            tab: active_tab_snapshot.clone(),
                            profile_pubkey: parsed_pubkey,
                            events: current_events_rc.clone(),
                            cached_muted_posts: cached_muted_posts.read().clone(),
                            cached_blocked_users: cached_blocked_users.read().clone(),
                            cached_muted_words: cached_muted_words.read().clone(),
                        }
                        if current_has_more {
                            div { id: "{sentinel_id}", class: "p-8 flex justify-center",
                                if *loading_events.read() {
                                    span { class: "flex items-center gap-2 text-sm text-muted-foreground",
                                        span { class: "inline-block w-4 h-4 border-2 border-current border-t-transparent rounded-full animate-spin" }
                                        "Loading more…"
                                    }
                                }
                            }
                        } else {
                            div { class: "p-8 text-center text-xs text-muted-foreground",
                                "You've reached the end"
                            }
                        }
                    } else {
                        div { class: "py-14 px-4 flex flex-col items-center text-center gap-3",
                            div { class: "w-14 h-14 rounded-full nb-orb-surface flex items-center justify-center",
                                {render_empty_state_icon(&active_tab_snapshot)}
                            }
                            p { class: "text-sm text-muted-foreground",
                                "{get_empty_state_message(&active_tab_snapshot)}"
                            }
                        }
                    }
                }
            }
        }

        // Lazy-mounted Modals & Overlays
        if *show_profile_modal.read() {
            ProfileEditorModal { show: show_profile_modal }
        }
        if *show_zap_modal.read() {
            ZapModal {
                recipient_pubkey: pubkey_hex.clone(),
                recipient_name: display_name_for_modals.clone(),
                lud16: profile_data.read().as_ref().and_then(|m| m.lud16.clone()),
                lud06: profile_data.read().as_ref().and_then(|m| m.lud06.clone()),
                event_id: None,
                initial_asset: *zap_initial_asset.read(),
                on_close: move |_| {
                    zap_initial_asset.set(None);
                    show_zap_modal.set(false);
                },
            }
        }
        if *show_followers_modal.read() {
            FollowersModal {
                pubkey: pubkey_hex.clone(),
                initial_tab: *followers_modal_tab.read(),
                initial_wot_only: *followers_modal_wot_only.read(),
                open: show_followers_modal,
            }
        }
        if *show_dm_dialog.read() {
            ProfileDmDialog {
                open: show_dm_dialog,
                pubkey: pubkey_hex.clone(),
                profile_data,
            }
        }
        if *show_info_dialog.read() {
            ProfileInfoDialog {
                open: show_info_dialog,
                pubkey: pubkey_hex.clone(),
                profile_data,
                is_own_profile,
            }
        }
        if *show_add_to_list_modal.read() {
            AddToPeopleListModal {
                person_pubkey: pubkey_hex.clone(),
                on_close: move |_| show_add_to_list_modal.set(false),
                on_added: move |_| show_add_to_list_modal.set(false),
            }
        }
        if *show_trust_sheet.read() {
            ProfileTrustSheet {
                open: show_trust_sheet,
                pubkey_hex: pubkey_hex.clone(),
                display_name: display_name_for_modals.clone(),
                ore_stats,
            }
        }
        if *show_report_modal.read() {
            ReportUserModal {
                open: show_report_modal,
                pubkey_hex: pubkey_hex.clone(),
                display_name: display_name_for_modals.clone(),
            }
        }
        if let Some(start_story) = *story_viewer_start.read()
            && let Some(group) = stories_state.read().group.clone()
        {
            StoryViewer {
                groups: vec![group],
                start_group: 0,
                start_story,
                on_close: move |_| {
                    *crate::stores::back_navigation::STORY_VIEWER_OPEN.write() = false;
                    story_viewer_start.set(None);
                },
            }
        }
    }
}

#[derive(Props, Clone)]
struct ProfileFeedListProps {
    list_id: String,
    tab: ProfileTab,
    profile_pubkey: Option<PublicKey>,
    events: Rc<Vec<NostrEvent>>,
    cached_muted_posts: Option<Rc<HashSet<String>>>,
    cached_blocked_users: Option<Rc<HashSet<String>>>,
    cached_muted_words: Option<Rc<HashSet<String>>>,
}

impl PartialEq for ProfileFeedListProps {
    fn eq(&self, other: &Self) -> bool {
        self.list_id == other.list_id
            && self.tab == other.tab
            && self.profile_pubkey == other.profile_pubkey
            && Rc::ptr_eq(&self.events, &other.events)
            && match (&self.cached_muted_posts, &other.cached_muted_posts) {
                (Some(a), Some(b)) => Rc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            }
            && match (&self.cached_blocked_users, &other.cached_blocked_users) {
                (Some(a), Some(b)) => Rc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            }
            && match (&self.cached_muted_words, &other.cached_muted_words) {
                (Some(a), Some(b)) => Rc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            }
    }
}

/// Memoized list/grid body for Profile tabs with O(1) `Rc::ptr_eq` diffing,
/// sliding DOM windowing, and shared viewport engagement count management.
#[component]
fn ProfileFeedList(props: ProfileFeedListProps) -> Element {
    let tab = props.tab;
    let multi_col_size: Option<usize> = match tab {
        ProfileTab::Media(MediaSubTab::Photos) => Some(3),
        ProfileTab::Media(MediaSubTab::Videos) => Some(2),
        ProfileTab::Media(MediaSubTab::Verts) => Some(3),
        _ => None,
    };
    let virtual_item_count = match multi_col_size {
        Some(cols) => props.events.len().div_ceil(cols),
        None => props.events.len(),
    };
    let head_key = props
        .events
        .first()
        .map(|ev| format!("{tab:?}:{}", ev.id.to_hex()));
    let window = crate::hooks::use_windowed_list_scoped(
        virtual_item_count,
        head_key,
        Some(props.list_id.clone()),
        crate::hooks::WindowConfig::FEED,
    );

    if let Some(cols) = multi_col_size {
        let (outer_class, row_grid_class) = match tab {
            ProfileTab::Media(MediaSubTab::Photos) => {
                ("flex flex-col gap-1 sm:gap-1.5 p-1.5 sm:p-2", "grid grid-cols-3 gap-1 sm:gap-1.5")
            }
            ProfileTab::Media(MediaSubTab::Videos) => {
                ("flex flex-col gap-4 p-4", "grid grid-cols-1 sm:grid-cols-2 gap-4")
            }
            ProfileTab::Media(MediaSubTab::Verts) => {
                ("flex flex-col gap-3 p-4", "grid grid-cols-2 sm:grid-cols-3 gap-3")
            }
            _ => ("flex flex-col gap-4 p-4", "grid grid-cols-1 gap-4"),
        };
        let row_range = window.range();
        return rsx! {
            div {
                id: "{props.list_id}",
                class: "{outer_class}",
                if window.top_spacer_px > 0.0 {
                    div {
                        aria_hidden: "true",
                        style: "height: {window.top_spacer_px:.0}px;",
                    }
                }
                for row_idx in row_range {
                    {
                        let start = row_idx.saturating_mul(cols);
                        let end = start.saturating_add(cols).min(props.events.len());
                        let row_events = &props.events[start..end];
                        let row_key = row_events
                            .first()
                            .map(|e| format!("row-{row_idx}-{}", e.id))
                            .unwrap_or_else(|| format!("row-{row_idx}"));
                        rsx! {
                            div {
                                key: "{row_key}",
                                class: "nb-virtual-item {row_grid_class}",
                                "data-virtual-index": "{row_idx}",
                                for (col_offset, event) in row_events.iter().enumerate() {
                                    div {
                                        key: "{event.id}",
                                        CardErrorBoundary {
                                            match &tab {
                                                ProfileTab::Media(MediaSubTab::Photos) => rsx! {
                                                    ProfilePhotoGridTile { event: event.clone() }
                                                },
                                                ProfileTab::Media(MediaSubTab::Videos) => rsx! {
                                                    VideoCard { event: event.clone() }
                                                },
                                                ProfileTab::Media(MediaSubTab::Verts) => {
                                                    let author_pk = event.pubkey.to_hex();
                                                    let all_verts: Vec<nostr::event::Event> = props.events.iter().cloned().collect();
                                                    let start_idx = start + col_offset;
                                                    let nav = navigator();
                                                    rsx! {
                                                        VertsVideoCard {
                                                            event: event.clone(),
                                                            on_open: move |_| {
                                                                let display = crate::stores::profiles::get_cached_profile(&author_pk)
                                                                    .and_then(|p| p.display_name.filter(|s| !s.trim().is_empty()).or(p.name))
                                                                    .unwrap_or_else(|| crate::utils::truncate_pubkey(&author_pk));
                                                                crate::stores::video_store::set_verts_playlist_handoff(
                                                                    crate::stores::video_store::VertsPlaylistHandoff {
                                                                        source: crate::stores::video_store::VertsSessionSource::Author {
                                                                            pubkey: author_pk.clone(),
                                                                            display_name: display,
                                                                        },
                                                                        events: all_verts.clone(),
                                                                        initial_index: start_idx,
                                                                        has_more: false,
                                                                        oldest_timestamp: all_verts
                                                                            .iter()
                                                                            .map(|e| e.created_at.as_secs())
                                                                            .min(),
                                                                        back_route: Some(
                                                                            nostrblue_core::route_paths::address(
                                                                                &crate::utils::nips::nip19_urls::profile_route_id(&author_pk),
                                                                            )
                                                                            .into(),
                                                                        ),
                                                                    },
                                                                );
                                                                nav.push(crate::routes::Route::VideosVerts {});
                                                            },
                                                        }
                                                    }
                                                }
                                                _ => rsx! {},
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                if window.bottom_spacer_px > 0.0 {
                    div {
                        aria_hidden: "true",
                        style: "height: {window.bottom_spacer_px:.0}px;",
                    }
                }
            }
        };
    }

    let container_class = match &tab {
        ProfileTab::Articles | ProfileTab::Sites => "flex flex-col gap-4 p-4",
        _ => "divide-y divide-border",
    };

    let slice = &props.events[window.range()];

    rsx! {
        div {
            id: "{props.list_id}",
            class: "{container_class}",
            if window.top_spacer_px > 0.0 {
                div {
                    aria_hidden: "true",
                    style: "height: {window.top_spacer_px:.0}px;",
                }
            }
            for (offset, event) in slice.iter().enumerate() {
                div {
                    key: "{event.id}",
                    class: "nb-virtual-item",
                    "data-virtual-index": (window.start + offset).to_string(),
                    CardErrorBoundary {
                        match &tab {
                            ProfileTab::Articles => rsx! {
                                ArticleCard { event: event.clone() }
                            },
                            ProfileTab::Sites => {
                                if let Some(manifest) = nostrblue_protocol::nsite::parse_manifest_event(event) {
                                    rsx! {
                                        crate::components::NsiteCard {
                                            manifest,
                                            compact: true,
                                        }
                                    }
                                } else {
                                    rsx! {}
                                }
                            }
                            ProfileTab::Events => rsx! {
                                div { class: "px-4 py-2",
                                    if event.kind.as_u16() == nostrblue_protocol::nip52::KIND_AVAILABILITY_TEMPLATE {
                                        if let Ok(template) = crate::utils::nip52::parse_availability_template(event) {
                                            crate::components::calendar::AvailabilityEmbedCard { template }
                                        } else {
                                            NoteCard {
                                                event: event.clone(),
                                                collapsible: true,
                                                managed_counts: true,
                                                cached_muted_posts: props.cached_muted_posts.clone(),
                                                cached_blocked_users: props.cached_blocked_users.clone(),
                                                cached_muted_words: props.cached_muted_words.clone(),
                                            }
                                        }
                                    } else if event.kind.as_u16() == nostrblue_protocol::nip52::KIND_CALENDAR {
                                        if let Ok(cal) = crate::utils::nip52::parse_calendar(event) {
                                            crate::components::calendar::CalendarCollectionCard { calendar: cal }
                                        } else {
                                            NoteCard {
                                                event: event.clone(),
                                                collapsible: true,
                                                managed_counts: true,
                                                cached_muted_posts: props.cached_muted_posts.clone(),
                                                cached_blocked_users: props.cached_blocked_users.clone(),
                                                cached_muted_words: props.cached_muted_words.clone(),
                                            }
                                        }
                                    } else if let Ok(cal_ev) = crate::utils::nip52::parse_calendar_event(event) {
                                        crate::components::calendar::CalendarEventEmbedCard {
                                            event: cal_ev,
                                            compact: false,
                                            show_rsvp_row: true,
                                            show_save: true,
                                        }
                                    } else {
                                        NoteCard {
                                            event: event.clone(),
                                            collapsible: true,
                                            managed_counts: true,
                                            cached_muted_posts: props.cached_muted_posts.clone(),
                                            cached_blocked_users: props.cached_blocked_users.clone(),
                                            cached_muted_words: props.cached_muted_words.clone(),
                                        }
                                    }
                                }
                            },
                            ProfileTab::Media(MediaSubTab::Photos) => rsx! {
                                ProfilePhotoGridTile { event: event.clone() }
                            },
                            ProfileTab::Media(MediaSubTab::Videos) => rsx! {
                                VideoCard { event: event.clone() }
                            },
                            ProfileTab::Media(MediaSubTab::Verts) => {
                                let author_pk = event.pubkey.to_hex();
                                let all_verts: Vec<nostr::event::Event> = props.events.iter().cloned().collect();
                                let start_idx = offset;
                                let nav = navigator();
                                rsx! {
                                    VertsVideoCard {
                                        event: event.clone(),
                                        on_open: move |_| {
                                            let display = crate::stores::profiles::get_cached_profile(&author_pk)
                                                .and_then(|p| p.display_name.filter(|s| !s.trim().is_empty()).or(p.name))
                                                .unwrap_or_else(|| crate::utils::truncate_pubkey(&author_pk));
                                            crate::stores::video_store::set_verts_playlist_handoff(
                                                crate::stores::video_store::VertsPlaylistHandoff {
                                                    source: crate::stores::video_store::VertsSessionSource::Author {
                                                        pubkey: author_pk.clone(),
                                                        display_name: display,
                                                    },
                                                    events: all_verts.clone(),
                                                    initial_index: start_idx,
                                                    has_more: false,
                                                    oldest_timestamp: all_verts
                                                        .iter()
                                                        .map(|e| e.created_at.as_secs())
                                                        .min(),
                                                    back_route: Some(
                                                        nostrblue_core::route_paths::address(
                                                            &crate::utils::nips::nip19_urls::profile_route_id(&author_pk),
                                                        )
                                                        .into(),
                                                    ),
                                                },
                                            );
                                            nav.push(crate::routes::Route::VideosVerts {});
                                        },
                                    }
                                }
                            },
                            ProfileTab::Likes => match event.kind.as_u16() {
                                20 => rsx! {
                                    div { class: "p-3", PhotoCard { event: event.clone() } }
                                },
                                21 | 22 | 34235 | 34236 => rsx! {
                                    div { class: "p-3", VideoCard { event: event.clone() } }
                                },
                                30023 => rsx! {
                                    div { class: "p-3", ArticleCard { event: event.clone() } }
                                },
                                _ => rsx! {
                                    NoteCard {
                                        event: event.clone(),
                                        collapsible: true,
                                        managed_counts: true,
                                        cached_muted_posts: props.cached_muted_posts.clone(),
                                        cached_blocked_users: props.cached_blocked_users.clone(),
                                        cached_muted_words: props.cached_muted_words.clone(),
                                    }
                                },
                            },
                            ProfileTab::Zaps(sub) => {
                                if let Some(profile_pk) = props.profile_pubkey {
                                    rsx! {
                                        ZapEntryCard {
                                            event: event.clone(),
                                            profile_pubkey: profile_pk,
                                            show_recipient: matches!(sub, ZapSubTab::Sent),
                                        }
                                    }
                                } else {
                                    rsx! {}
                                }
                            }
                            _ => {
                                if is_repost(event) {
                                    let original = extract_reposted_event(event)
                                        .ok()
                                        .or_else(|| {
                                            use crate::stores::entity_store::EntityStoreExt;
                                            REPOST_ORIGINALS.resolve().get_tracked(&event.id)
                                        });
                                    match original {
                                        Some(original_event) => {
                                            let repost_info = Some((event.pubkey, event.created_at));
                                            match original_event.kind.as_u16() {
                                                20 => rsx! {
                                                    div { class: "p-3",
                                                        crate::components::RepostAttributionRow {
                                                            reposter_pubkey: event.pubkey,
                                                            repost_timestamp: event.created_at,
                                                            repost_others_count: 0,
                                                        }
                                                        PhotoCard { event: original_event }
                                                    }
                                                },
                                                21 | 22 => rsx! {
                                                    div { class: "p-3",
                                                        crate::components::RepostAttributionRow {
                                                            reposter_pubkey: event.pubkey,
                                                            repost_timestamp: event.created_at,
                                                            repost_others_count: 0,
                                                        }
                                                        VideoCard { event: original_event }
                                                    }
                                                },
                                                30023 => rsx! {
                                                    div { class: "p-3",
                                                        crate::components::RepostAttributionRow {
                                                            reposter_pubkey: event.pubkey,
                                                            repost_timestamp: event.created_at,
                                                            repost_others_count: 0,
                                                        }
                                                        ArticleCard { event: original_event }
                                                    }
                                                },
                                                _ => rsx! {
                                                    NoteCard {
                                                        event: original_event,
                                                        repost_info,
                                                        collapsible: true,
                                                        managed_counts: true,
                                                        cached_muted_posts: props.cached_muted_posts.clone(),
                                                        cached_blocked_users: props.cached_blocked_users.clone(),
                                                        cached_muted_words: props.cached_muted_words.clone(),
                                                    }
                                                },
                                            }
                                        }
                                        None => {
                                            let target = repost_original_ref(event)
                                                .and_then(|id| id.to_bech32().ok())
                                                .map(|addr| crate::routes::Route::Nip19Handler {
                                                    identifier: addr,
                                                });
                                            rsx! {
                                                div {
                                                    class: "px-4 py-3 flex items-center gap-2 text-sm text-muted-foreground",
                                                    Repeat2Icon { class: "w-4 h-4".to_string() }
                                                    if let Some(route) = target {
                                                        Link { to: route, class: "hover:underline", "Reposted event" }
                                                    } else {
                                                        span { "Reposted event" }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                } else {
                                    rsx! {
                                        NoteCard {
                                            event: event.clone(),
                                            collapsible: true,
                                            managed_counts: true,
                                            show_reply_context: matches!(tab, ProfileTab::Replies | ProfileTab::Mutual),
                                            cached_muted_posts: props.cached_muted_posts.clone(),
                                            cached_blocked_users: props.cached_blocked_users.clone(),
                                            cached_muted_words: props.cached_muted_words.clone(),
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if window.bottom_spacer_px > 0.0 {
                div {
                    aria_hidden: "true",
                    style: "height: {window.bottom_spacer_px:.0}px;",
                }
            }
        }
    }
}

#[component]
fn ProfileTabSkeleton(tab: ProfileTab) -> Element {
    match tab {
        ProfileTab::Articles => rsx! {
            div { class: "grid grid-cols-1 gap-4 p-4",
                for _ in 0..3 {
                    ArticleCardSkeleton {}
                }
            }
        },
        ProfileTab::Media(MediaSubTab::Photos) => rsx! {
            div { class: "grid grid-cols-3 gap-1 sm:gap-1.5 p-1.5 sm:p-2 animate-pulse",
                for _ in 0..9 {
                    div { class: "aspect-square bg-muted rounded-md" }
                }
            }
        },
        ProfileTab::Media(MediaSubTab::Videos) => rsx! {
            div { class: "grid grid-cols-1 sm:grid-cols-2 gap-4 p-4 animate-pulse",
                for _ in 0..4 {
                    div { class: "aspect-video bg-muted rounded-xl" }
                }
            }
        },
        ProfileTab::Media(MediaSubTab::Verts) => rsx! {
            div { class: "grid grid-cols-2 sm:grid-cols-3 gap-3 p-4 animate-pulse",
                for _ in 0..6 {
                    div { class: "aspect-[9/16] bg-muted rounded-xl" }
                }
            }
        },
        _ => rsx! {
            div { class: "divide-y divide-border",
                for _ in 0..5 {
                    NoteCardSkeleton {}
                }
            }
        },
    }
}
