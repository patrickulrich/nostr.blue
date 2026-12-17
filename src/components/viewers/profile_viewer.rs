use crate::components::icons::Repeat2Icon;
use crate::components::viewers::profile::cards::{ProfileTabButton, VertsVideoCard, ZapEntryCard};
use crate::components::viewers::profile::header::ProfileHeader;
use crate::components::viewers::profile::info_dialog::{ProfileDmDialog, ProfileInfoDialog};
use crate::components::viewers::profile::loader::{build_tab_filter, process_tab_events};
use crate::components::viewers::profile::tab_loader::{
    spawn_load_more_events, spawn_profile_metadata_load, spawn_profile_tab_load,
};
use crate::components::viewers::profile::types::{
    dedupe_articles_by_address, default_tab_data_map, get_display_name, get_empty_state_icon,
    get_empty_state_message, TabData,
};
use crate::components::viewers::profile::{MediaSubTab, ProfileTab, ZapSubTab};
use crate::components::{
    AddToPeopleListModal, ArticleCard, ArticleCardSkeleton, ClientInitializing, FollowersModal,
    FollowersTab, NoteCard, PhotoCard, PinnedNotesCarousel, ProfileEditorModal, VideoCard,
    ZapModal,
};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::hooks::{use_infinite_scroll_with_generation, use_mute_block_cache};
use crate::services::{nip05, profile_stats};
use crate::stores::{auth_store, nostr_client, pinned_notes};
use crate::utils::article_meta::get_published_at;
use crate::utils::pagination::is_likely_future;
use crate::utils::repost::{extract_reposted_event, repost_original_ref};
use dioxus::prelude::*;
use nostr::event::Event as NostrEvent;
use nostr::nips::nip19::ToBech32;
use nostr_sdk::prelude::*;

/// Resolved originals for e-tag-only NIP-18 reposts (empty `content`; the
/// `e` tag is the authoritative reference) on the visited profile — filled
/// by background hydration (see [`spawn_profile_repost_hydration`]) so the
/// render path can unwrap them exactly like embedded-JSON reposts. Keyed
/// by repost event id; cleared when the profile changes.
static REPOST_ORIGINALS: crate::stores::entity_store::GlobalEntityStore<nostr::event::EventId, NostrEvent> =
    Global::new(|| crate::stores::entity_store::EntityMap::new(500));

/// Clear cached hydrated repost originals (e.g., on logout).
pub fn clear_repost_originals() {
    use crate::stores::entity_store::EntityStoreExt;
    if dioxus_core::Runtime::try_current().is_some() {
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
            .insert_entry(nostr::event::EventId::from_slice(&[0xAB; 32]).unwrap(), note);
    }

    pub(crate) fn is_cleared() -> bool {
        REPOST_ORIGINALS.resolve().snapshot_entries().is_empty()
    }
}

/// Hydrate the originals of a page's e-tag-only reposts in the background
/// and fill [`REPOST_ORIGINALS`]: one bounded `ids` REQ per batch
/// (`feeds::repost_hydration`), unfound originals land on its dead-list so
/// they don't become a per-render fetch storm. Fire-and-forget — the render
/// path shows a compact placeholder until (unless) the original resolves.
pub(crate) fn spawn_profile_repost_hydration(events: &[NostrEvent]) {
    use crate::stores::entity_store::EntityStoreExt;
    if dioxus_core::Runtime::try_current().is_none() {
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
    let count = candidates.len();
    log::debug!("Profile repost hydration: resolving {} original(s)", count);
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
pub fn ProfileViewer(pubkey: String) -> Element {
    let mut profile_data = use_signal(|| None::<nostr::nips::nip01::Metadata>);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let mut metadata_error = use_signal(|| None::<String>);
    let mut retry_count = use_signal(|| 0u32);
    let mut active_tab = use_signal(|| ProfileTab::Posts);
    let mut tab_data = use_signal(default_tab_data_map);
    let mut loading_events = use_signal(|| false);
    let mut current_tab_has_more = use_signal(|| true);
    let mut is_following = use_signal(|| false);
    let follow_loading = use_signal(|| false);
    let mut follows_you = use_signal(|| false);
    let mut following_count = use_signal(|| 0);
    let mut followers_count = use_signal(|| 0);
    let mut post_count = use_signal(|| 0);
    let show_profile_modal = use_signal(|| false);
    let show_dm_dialog = use_signal(|| false);
    let show_info_dialog = use_signal(|| false);
    let mut show_zap_modal = use_signal(|| false);
    let mut show_add_to_list_modal = use_signal(|| false);
    let show_followers_modal = use_signal(|| false);
    let followers_modal_tab = use_signal(|| FollowersTab::Following);
    let mut pinned_events = use_signal(Vec::<NostrEvent>::new);
    let mut pinned_loading = use_signal(|| true);
    let mut user_write_relays = use_signal(Vec::<String>::new);
    let request_id = use_stale_guard();
    let mut current_pubkey = use_signal(|| pubkey.clone());
    let feed_reset_generation = use_stale_guard();

    // The events sentinel unmounts when the pubkey resets (tab_data cleared,
    // current_tab_has_more forced true) and when switching to a not-yet-loaded
    // tab empties the current list. Bump the generation so the observer
    // re-attaches to the sentinel that mounts with the new data.
    use_effect(move || {
        let _ = *active_tab.read();
        feed_reset_generation.bump();
    });

    let (cached_muted_posts, cached_blocked_users, cached_muted_words) = use_mute_block_cache();
    let pubkey_for_display = pubkey.clone();
    let pubkey_for_dm = pubkey.clone();
    let pubkey_for_info = pubkey.clone();
    let pubkey_for_pinned = pubkey.clone();
    let pubkey_for_list = pubkey.clone();
    let parsed_pubkey = crate::utils::nips::nip19::parse_pubkey(&pubkey);
    let auth = auth_store::AUTH_STATE.read();
    let is_authenticated = auth.is_authenticated;
    let is_own_profile = auth
        .pubkey
        .as_ref()
        .and_then(|pk| PublicKey::parse(pk).ok())
        .and_then(|user_pk| parsed_pubkey.map(|profile_pk| user_pk == profile_pk))
        .unwrap_or(false);

    use_effect(use_reactive(&pubkey, move |_new_pubkey| {
        request_id.bump();
        current_pubkey.set(_new_pubkey.clone());
        profile_data.set(None);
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
        is_following.set(false);
        follows_you.set(false);
        following_count.set(0);
        followers_count.set(0);
        post_count.set(0);
        pinned_events.set(Vec::new());
        pinned_loading.set(true);
        user_write_relays.set(Vec::new());
    }));

    use_effect(use_reactive(
        (
            &pubkey_for_pinned,
            &*nostr_client::CLIENT_INITIALIZED.read(),
            &*nostr_client::HAS_SIGNER.read(),
        ),
        move |(pubkey_str, client_initialized, has_signer)| {
            if !client_initialized || (auth_store::is_authenticated() && !has_signer) {
                return;
            }
            pinned_loading.set(true);
            let current_id = request_id.current();
            let rid = request_id;
            spawn(async move {
                match pinned_notes::fetch_pinned_notes_for_user(&pubkey_str).await {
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
                        if rid.current() != current_id {
                            return;
                        }
                        log::warn!("Failed to fetch pinned notes: {}", e);
                        pinned_events.set(Vec::new());
                    }
                }
                if rid.current() == current_id {
                    pinned_loading.set(false);
                }
            });
        },
    ));

    use_effect(use_reactive(
        (
            &pubkey,
            &*nostr_client::CLIENT_INITIALIZED.read(),
            &*retry_count.read(),
            &*nostr_client::HAS_SIGNER.read(),
        ),
        move |(pubkey_str, client_initialized, _retry, has_signer)| {
            if !client_initialized || (auth_store::is_authenticated() && !has_signer) {
                return;
            }
            spawn_profile_metadata_load(
                pubkey_str,
                request_id,
                profile_data,
                loading,
                error,
                metadata_error,
                user_write_relays,
            );
        },
    ));

    use_effect(use_reactive(
        (
            &pubkey,
            &*active_tab.read(),
            &*nostr_client::CLIENT_INITIALIZED.read(),
            &*nostr_client::HAS_SIGNER.read(),
        ),
        move |(pubkey_str, tab, client_initialized, has_signer)| {
            if !client_initialized || (auth_store::is_authenticated() && !has_signer) {
                return;
            }
            spawn_profile_tab_load(
                pubkey_str,
                tab,
                request_id,
                tab_data,
                loading_events,
                current_tab_has_more,
                post_count,
                user_write_relays,
            );
        },
    ));

    use_effect(use_reactive(&pubkey, move |pubkey_str| {
        if !*nostr_client::CLIENT_INITIALIZED.read() {
            return;
        }
        let is_auth = auth_store::is_authenticated();
        let my_pubkey = auth_store::get_pubkey();
        let current_id = request_id.current();
        let rid = request_id;
        let hex_pubkey = match crate::utils::nips::nip19::parse_pubkey(&pubkey_str) {
            Some(pk) => pk.to_hex(),
            None => return,
        };
        let hex_for_following = hex_pubkey.clone();
        let hex_for_stats = hex_pubkey.clone();

        spawn(async move {
            if is_auth
                && let Ok(following) = nostr_client::is_following(hex_for_following).await {
                    if rid.current() != current_id {
                        return;
                    }
                    is_following.set(following);
                }
        });
        spawn(async move {
            if let Ok(contacts) = nostr_client::fetch_contacts(hex_pubkey).await {
                if rid.current() != current_id {
                    return;
                }
                following_count.set(contacts.len());
                if is_auth
                    && let Some(ref my_pk) = my_pubkey
                        && let Ok(pk) = PublicKey::parse(my_pk) {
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
    }));

    // Live-tail subscription for newly published events on simple tabs.
    {
        let live_tab = active_tab.read().clone();
        let live_td = tab_data.read();
        let live_loaded = live_td.get(&live_tab).map(|d| d.loaded).unwrap_or(false);
        let live_since = live_td
            .get(&live_tab)
            .and_then(|d| d.events.first())
            .map(|e| e.created_at);
        drop(live_td);
        let is_simple_tab = !matches!(live_tab, ProfileTab::Likes | ProfileTab::Zaps(_));
        let live_filter: Option<Filter> =
            if live_loaded && *nostr_client::CLIENT_INITIALIZED.read() && is_simple_tab {
                live_since.and_then(|since| {
                    crate::utils::nips::nip19::parse_pubkey(&pubkey)
                        .map(|pk| build_tab_filter(pk, &live_tab, None, 10).since(since))
                })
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
            move |event: &nostr::event::Event| {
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
                let existing_ids: std::collections::HashSet<_> =
                    existing.events.iter().map(|e| e.id).collect();
                let new: Vec<_> = processed
                    .into_iter()
                    .filter(|e| !existing_ids.contains(&e.id))
                    .collect();
                if new.is_empty() {
                    return;
                }
                let mut merged = existing.events;
                merged.extend(new);
                if matches!(tab_live, ProfileTab::Articles) {
                    merged = dedupe_articles_by_address(merged);
                    merged.sort_by_key(|e| std::cmp::Reverse(get_published_at(e)));
                } else {
                    merged.sort_by_key(|e| std::cmp::Reverse(e.created_at));
                }
                let merged_len = merged.len();
                data_map.insert(
                    tab_live.clone(),
                    TabData {
                        events: merged,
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
        log::info!("load_more called for tab {:?}", tab);
        let (has_more, until) = {
            let data = tab_data.read();
            data.get(&tab)
                .map(|tab_state| (tab_state.has_more, tab_state.oldest_timestamp))
                .unwrap_or((false, None))
        };
        log::info!(
            "load_more: has_more={}, loading={}, until={:?}",
            has_more,
            *loading_events.read(),
            until
        );
        if *loading_events.read() || !has_more {
            log::info!("load_more: bailing early");
            return;
        }
        let pubkey_str = current_pubkey.read().clone();
        spawn_load_more_events(
            pubkey_str,
            tab,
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

    {
        let pubkey_for_nip05 = pubkey.clone();
        use_effect(move || {
            if let Some(metadata) = profile_data.read().as_ref()
                && let Some(nip05_str) = &metadata.nip05
                    && !nip05_str.is_empty() {
                        let pk_hex = crate::utils::nips::nip19::parse_pubkey(&pubkey_for_nip05)
                            .map(|p| p.to_hex())
                            .unwrap_or_else(|| pubkey_for_nip05.clone());
                        nip05::verify_nip05(&pk_hex, nip05_str);
                    }
        });
    }

    let active_tab_snapshot = active_tab.read().clone();
    let is_grid_tab = matches!(
        active_tab_snapshot,
        ProfileTab::Articles | ProfileTab::Media(MediaSubTab::Verts)
    );
    let active_tab_len = if is_grid_tab {
        0
    } else {
        tab_data
            .read()
            .get(&active_tab_snapshot)
            .map(|d| d.events.len())
            .unwrap_or(0)
    };
    let profile_list_id = use_hook(|| format!("nb-profile-list-{}", uuid::Uuid::new_v4()));
    let profile_list_window = crate::hooks::use_windowed_list_scoped(
        active_tab_len,
        None,
        Some(profile_list_id.clone()),
        crate::hooks::WindowConfig::FEED,
    );

    rsx! {
        div { class: "min-h-screen",
            ProfileHeader {
                pubkey: pubkey.clone(),
                is_own_profile,
                is_authenticated,
                profile_data,
                metadata_error,
                retry_count,
                active_tab,
                post_count,
                is_following,
                follow_loading,
                follows_you,
                following_count,
                followers_count,
                show_profile_modal,
                show_dm_dialog,
                show_info_dialog,
                show_zap_modal,
                show_add_to_list_modal,
                show_followers_modal,
                followers_modal_tab,
            }
            div { class: "border-b border-border sticky top-[57px] bg-background z-10",
                div { class: "flex overflow-x-auto scrollbar-hide",
                    ProfileTabButton {
                        label: "Posts",
                        active: matches!(*active_tab.read(), ProfileTab::Posts),
                        onclick: move |_| active_tab.set(ProfileTab::Posts),
                    }
                    ProfileTabButton {
                        label: "Replies",
                        active: matches!(*active_tab.read(), ProfileTab::Replies),
                        onclick: move |_| active_tab.set(ProfileTab::Replies),
                    }
                    ProfileTabButton {
                        label: "Articles",
                        active: matches!(*active_tab.read(), ProfileTab::Articles),
                        onclick: move |_| active_tab.set(ProfileTab::Articles),
                    }
                    ProfileTabButton {
                        label: "Media",
                        active: matches!(*active_tab.read(), ProfileTab::Media(_)),
                        onclick: move |_| active_tab.set(ProfileTab::Media(MediaSubTab::Photos)),
                    }
                    ProfileTabButton {
                        label: "Likes",
                        active: matches!(*active_tab.read(), ProfileTab::Likes),
                        onclick: move |_| active_tab.set(ProfileTab::Likes),
                    }
                    ProfileTabButton {
                        label: "Zaps",
                        active: matches!(*active_tab.read(), ProfileTab::Zaps(_)),
                        onclick: move |_| active_tab.set(ProfileTab::Zaps(ZapSubTab::Received)),
                    }
                }
                if matches!(*active_tab.read(), ProfileTab::Media(_)) {
                    div { class: "flex gap-2 px-4 py-2 bg-accent/10",
                        button {
                            class: if matches!(*active_tab.read(), ProfileTab::Media(MediaSubTab::Photos)) { "px-4 py-2 rounded-full bg-primary text-primary-foreground font-medium" } else { "px-4 py-2 rounded-full hover:bg-accent font-medium" },
                            onclick: move |_| active_tab.set(ProfileTab::Media(MediaSubTab::Photos)),
                            "Photos"
                        }
                        button {
                            class: if matches!(*active_tab.read(), ProfileTab::Media(MediaSubTab::Videos)) { "px-4 py-2 rounded-full bg-primary text-primary-foreground font-medium" } else { "px-4 py-2 rounded-full hover:bg-accent font-medium" },
                            onclick: move |_| active_tab.set(ProfileTab::Media(MediaSubTab::Videos)),
                            "Videos"
                        }
                        button {
                            class: if matches!(*active_tab.read(), ProfileTab::Media(MediaSubTab::Verts)) { "px-4 py-2 rounded-full bg-primary text-primary-foreground font-medium" } else { "px-4 py-2 rounded-full hover:bg-accent font-medium" },
                            onclick: move |_| active_tab.set(ProfileTab::Media(MediaSubTab::Verts)),
                            "Verts"
                        }
                    }
                }
                if matches!(*active_tab.read(), ProfileTab::Zaps(_)) {
                    div { class: "flex gap-2 px-4 py-2 bg-accent/10",
                        button {
                            class: if matches!(*active_tab.read(), ProfileTab::Zaps(ZapSubTab::Sent)) { "px-4 py-2 rounded-full bg-primary text-primary-foreground font-medium" } else { "px-4 py-2 rounded-full hover:bg-accent font-medium" },
                            onclick: move |_| active_tab.set(ProfileTab::Zaps(ZapSubTab::Sent)),
                            "Sent"
                        }
                        button {
                            class: if matches!(*active_tab.read(), ProfileTab::Zaps(ZapSubTab::Received)) { "px-4 py-2 rounded-full bg-primary text-primary-foreground font-medium" } else { "px-4 py-2 rounded-full hover:bg-accent font-medium" },
                            onclick: move |_| active_tab.set(ProfileTab::Zaps(ZapSubTab::Received)),
                            "Received"
                        }
                    }
                }
            }
            div {
                {
                    let tab = active_tab.read().clone();
                    let current_events = tab_data
                        .read()
                        .get(&tab)
                        .map(|d| d.events.clone())
                        .unwrap_or_default();
                    let current_has_more = tab_data
                        .read()
                        .get(&tab)
                        .map(|d| d.has_more)
                        .unwrap_or(false);
                    let tab_loaded = tab_data
                        .read()
                        .get(&tab)
                        .map(|d| d.loaded)
                        .unwrap_or(false);
                    log::debug!(
                        "Rendering tab {:?}: {} events, has_more={}, sentinel_signal={}",
                        tab,
                        current_events.len(),
                        current_has_more,
                        *current_tab_has_more.read()
                    );
                    rsx! {
                        if matches!(tab, ProfileTab::Posts) && !pinned_events.read().is_empty() {
                            div { class: "border-b border-border",
                                div { class: "py-3",
                                    h3 { class: "px-4 text-sm font-semibold text-muted-foreground mb-2", "Pinned" }
                                    PinnedNotesCarousel { events: pinned_events.read().clone() }
                                }
                            }
                        }
                        if !*nostr_client::CLIENT_INITIALIZED.read()
                            || (!tab_loaded && current_events.is_empty())
                            || (*loading_events.read() && current_events.is_empty())
                        {
                            match &tab {
                                ProfileTab::Articles => rsx! {
                                    div { class: "grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-6 p-4",
                                        for _ in 0..6 {
                                            ArticleCardSkeleton {}
                                        }
                                    }
                                },
                                _ => rsx! {
                                    ClientInitializing {}
                                },
                            }
                        } else if !current_events.is_empty() {
                            div {
                                id: "{profile_list_id}",
                                class: match &tab {
                                    ProfileTab::Articles => {
                                        "grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-6 p-4"
                                    }
                                    ProfileTab::Media(MediaSubTab::Verts) => {
                                        "grid grid-cols-2 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5 gap-3 p-4"
                                    }
                                    _ => "divide-y divide-border",
                                },
                                if !is_grid_tab && profile_list_window.top_spacer_px > 0.0 {
                                    div {
                                        aria_hidden: "true",
                                        style: "height: {profile_list_window.top_spacer_px:.0}px;",
                                    }
                                }
                                for (offset, event) in (if is_grid_tab { &current_events[..] } else { &current_events[profile_list_window.range()] }).iter().enumerate() {
                                    div {
                                        key: "{event.id}",
                                        class: "nb-virtual-item",
                                        "data-virtual-index": if is_grid_tab { offset.to_string() } else { (profile_list_window.start + offset).to_string() },
                                        crate::components::CardErrorBoundary {
                                            match &tab {
                                                ProfileTab::Articles => rsx! {
                                                    ArticleCard { event: event.clone() }
                                                },
                                                ProfileTab::Media(MediaSubTab::Photos) => rsx! {
                                                    PhotoCard { event: event.clone() }
                                                },
                                                ProfileTab::Media(MediaSubTab::Videos) => rsx! {
                                                    VideoCard { event: event.clone() }
                                                },
                                                ProfileTab::Media(MediaSubTab::Verts) => rsx! {
                                                    VertsVideoCard { event: event.clone() }
                                                },
                                                ProfileTab::Likes => {
                                                    match event.kind.as_u16() {
                                                        20 => rsx! {
                                                            PhotoCard { event: event.clone() }
                                                        },
                                                        21 | 22 => rsx! {
                                                            VideoCard { event: event.clone() }
                                                        },
                                                        30023 => rsx! {
                                                            ArticleCard { event: event.clone() }
                                                        },
                                                        _ => rsx! {
                                                            NoteCard {
                                                                event: event.clone(),
                                                                collapsible: true,
                                                                cached_muted_posts: cached_muted_posts.read().clone(),
                                                                cached_blocked_users: cached_blocked_users.read().clone(),
                                                                cached_muted_words: cached_muted_words.read().clone(),
                                                            }
                                                        },
                                                    }
                                                }
                                                ProfileTab::Zaps(sub) => {
                                                    if let Ok(profile_pk) = PublicKey::parse(&pubkey) {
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
                                                    if event.kind == Kind::Repost {
                                                        let original = extract_reposted_event(event)
                                                            .ok()
                                                            .or_else(|| {
                                                                use crate::stores::entity_store::EntityStoreExt;
                                                                REPOST_ORIGINALS.resolve().get_tracked(&event.id)
                                                            });
                                                        match original {
                                                            Some(original_event) => {
                                                                let repost_info = Some((event.pubkey, event.created_at));
                                                                rsx! {
                                                                    NoteCard {
                                                                        event: original_event,
                                                                        repost_info,
                                                                        collapsible: true,
                                                                        cached_muted_posts: cached_muted_posts.read().clone(),
                                                                        cached_blocked_users: cached_blocked_users.read().clone(),
                                                                        cached_muted_words: cached_muted_words.read().clone(),
                                                                    }
                                                                }
                                                            }
                                                            None => {
                                                                let target = repost_original_ref(event)
                                                                    .and_then(|id| id.to_bech32().ok())
                                                                    .map(|addr| crate::routes::Route::Nip19Handler { identifier: addr });
                                                                rsx! {
                                                                    div {
                                                                        class: "px-4 py-3 border-b border-border flex items-center gap-2 text-sm text-muted-foreground",
                                                                        Repeat2Icon { class: "w-4 h-4".to_string() }
                                                                        if let Some(route) = target {
                                                                            Link { to: route, class: "hover:underline", "Reposted note" }
                                                                        } else {
                                                                            span { "Reposted note" }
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
                                                                cached_muted_posts: cached_muted_posts.read().clone(),
                                                                cached_blocked_users: cached_blocked_users.read().clone(),
                                                                cached_muted_words: cached_muted_words.read().clone(),
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                                if !is_grid_tab && profile_list_window.bottom_spacer_px > 0.0 {
                                    div {
                                        aria_hidden: "true",
                                        style: "height: {profile_list_window.bottom_spacer_px:.0}px;",
                                    }
                                }
                            }
                            if current_has_more {
                                div { id: "{sentinel_id}", class: "p-8 flex justify-center",
                                    if *loading_events.read() {
                                        span { class: "flex items-center gap-2 text-muted-foreground",
                                            span { class: "inline-block w-5 h-5 border-2 border-current border-t-transparent rounded-full animate-spin" }
                                            "Loading more..."
                                        }
                                    }
                                }
                            } else if !current_events.is_empty() {
                                div { class: "p-8 text-center text-muted-foreground", "You've reached the end" }
                            }
                        } else {
                            div { class: "text-center py-12",
                                div { class: "text-6xl mb-4", "{get_empty_state_icon(&active_tab.read())}" }
                                p { class: "text-muted-foreground", "{get_empty_state_message(&active_tab.read())}" }
                            }
                        }
                    }
                }
            }
        }
        ProfileEditorModal { show: show_profile_modal }
        if *show_zap_modal.read() {
            ZapModal {
                recipient_pubkey: parsed_pubkey
                    .map(|pk| pk.to_hex())
                    .unwrap_or_else(|| pubkey.clone()),
                recipient_name: profile_data
                    .read()
                    .as_ref()
                    .map(|m| get_display_name(m, &pubkey_for_display))
                    .unwrap_or_else(|| "user".to_string()),
                lud16: profile_data.read().as_ref().and_then(|m| m.lud16.clone()),
                lud06: profile_data.read().as_ref().and_then(|m| m.lud06.clone()),
                event_id: None,
                on_close: move |_| show_zap_modal.set(false),
            }
        }
        FollowersModal {
            pubkey: pubkey.clone(),
            initial_tab: *followers_modal_tab.read(),
            open: show_followers_modal,
        }
        ProfileDmDialog {
            open: show_dm_dialog,
            pubkey: pubkey_for_dm,
            profile_data,
        }
        ProfileInfoDialog {
            open: show_info_dialog,
            pubkey: pubkey_for_info,
            profile_data,
            is_own_profile,
        }
        if *show_add_to_list_modal.read() {
            AddToPeopleListModal {
                person_pubkey: pubkey_for_list,
                on_close: move |_| show_add_to_list_modal.set(false),
                on_added: move |_| show_add_to_list_modal.set(false),
            }
        }
    }
}
