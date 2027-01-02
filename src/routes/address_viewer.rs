use crate::components::client_initializing::ClientInitializing;
use crate::components::icons::{AlertTriangleIcon, ArrowLeftIcon, RefreshIcon, SpinnerIcon};
use crate::components::viewers::*;
use crate::routes::Route;
use crate::stores::nostr_client::fetching::fetch_event_targeted;
use crate::utils::nips::nip19::parse_event_id;
use crate::stores::nostr_client::CLIENT_INITIALIZED;
use crate::utils::route_for_kind::content_label_for_kind;
use dioxus::prelude::*;
use nostr_sdk::prelude::*;
use crate::hooks::use_stale_guard::use_stale_guard;

/// Synchronously decode `npub1…` or `nprofile1…` profile addresses into
/// `(canonical_pubkey_hex, relay_hints)` on frame 0 so navigating to any user
/// profile bypasses `AddressState::Loading` and `USER_RELAYS_APPLIED` delays.
fn try_decode_profile_address(address: &str) -> Option<(String, Vec<String>)> {
    let trimmed = nostrblue_protocol::deep_links::without_any_nostr_scheme(address);
    let lower = trimmed.to_ascii_lowercase();
    if !lower.starts_with("npub1") && !lower.starts_with("nprofile1") {
        return None;
    }
    match Nip19::from_bech32(trimmed).ok()? {
        Nip19::Pubkey(pubkey) => Some((pubkey.to_hex(), Vec::new())),
        Nip19::Profile(profile) => {
            let hints = profile.relays.iter().map(|r| r.to_string()).collect();
            Some((profile.public_key.to_hex(), hints))
        }
        _ => None,
    }
}

/// Synchronously decode a Kind 30311 NIP-53 Live Stream `naddr1…` into its
/// `(canonical_naddr, coord_str, relay_hints)` on frame 0 so opening a live
/// stream URL never flashes `AddressState::Loading` or tears down the active
/// `LiveStreamPlayer` when async signer / NIP-65 relays settle.
fn try_decode_live_stream_address(address: &str) -> Option<(String, String, Vec<String>)> {
    let (clean, _) = extract_invite_code(address);
    let trimmed = nostrblue_protocol::deep_links::without_any_nostr_scheme(clean);
    if !trimmed.to_ascii_lowercase().starts_with("naddr1") {
        return None;
    }
    match Nip19::from_bech32(trimmed).ok()? {
        Nip19::Coordinate(coord) if coord.coordinate.kind.as_u16() == 30311 => {
            let hints = coord.relays.iter().map(|r| r.to_string()).collect();
            let coord_str = format!(
                "{}:{}:{}",
                coord.coordinate.kind.as_u16(),
                coord.coordinate.public_key.to_hex(),
                coord.coordinate.identifier
            );
            Some((trimmed.to_string(), coord_str, hints))
        }
        _ => None,
    }
}

#[component]
pub fn AddressViewer(address: String) -> Element {
    let sync_profile = try_decode_profile_address(&address);
    let is_sync_profile = sync_profile.is_some();
    let sync_live_stream = (!is_sync_profile)
        .then(|| try_decode_live_stream_address(&address))
        .flatten();
    let is_sync_live = sync_live_stream.is_some();
    let mut state: Signal<AddressState> = use_signal(|| {
        if let Some((ref naddr, _, _)) = sync_live_stream {
            AddressState::LiveStream {
                note_id: naddr.clone(),
            }
        } else {
            AddressState::Loading
        }
    });
    let mut resolved_address: Signal<Option<String>> = use_signal(|| {
        sync_live_stream.as_ref().map(|_| address.clone())
    });
    let retry_nonce = use_stale_guard();
    let resolve_guard = use_stale_guard();

    use_drop(move || {
        resolve_guard.bump();
        *crate::stores::ui::back_navigation::ADDRESS_WIDE_MODE.write() = false;
        *crate::stores::ui::back_navigation::ADDRESS_FULL_VIEWPORT_MODE.write() = false;
        *crate::stores::ui::back_navigation::ADDRESS_CUSTOM_HEADER_ACTIVE.write() = false;
    });

    // Record supplementary `nprofile` relay hints in an effect (never mutate a
    // GlobalSignal during render) so they merge with NIP-65 instead of shadowing it.
    let sync_hints_for_effect = sync_profile.clone();
    use_effect(use_reactive(&sync_hints_for_effect, move |decoded| {
        if let Some((pubkey_hex, hints)) = decoded {
            *crate::stores::ui::back_navigation::ADDRESS_WIDE_MODE.write() = false;
            *crate::stores::ui::back_navigation::ADDRESS_FULL_VIEWPORT_MODE.write() = false;
            *crate::stores::ui::back_navigation::ADDRESS_CUSTOM_HEADER_ACTIVE.write() = false;
            if !hints.is_empty() {
                crate::stores::relay::coverage::record_relay_hints(&pubkey_hex, &hints);
            }
        }
    }));

    // Record supplementary `naddr` relay hints for synchronous live streams and keep
    // `state` in sync when navigating directly between two live stream addresses.
    let sync_live_for_effect = sync_live_stream.clone();
    let addr_for_sync_live = address.clone();
    use_effect(use_reactive(
        (&addr_for_sync_live, &sync_live_for_effect),
        move |(addr, decoded)| {
            if let Some((naddr, coord_str, hints)) = decoded {
                if !hints.is_empty() {
                    crate::stores::relay::hint_index::record_coordinate_hints(&coord_str, &hints);
                }
                let next = AddressState::LiveStream { note_id: naddr };
                if *state.peek() != next {
                    state.set(next);
                }
                resolved_address.set(Some(addr));
            }
        },
    ));

    // Read tracked: a retry bumps the guard, which re-renders this component
    // and so re-runs the effect below with the new stamp.
    let retry = retry_nonce.track();
    let has_signer = *crate::stores::nostr_client::HAS_SIGNER.read();
    let relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
    let relays_ready = !has_signer || relays_applied;
    use_effect(use_reactive(
        (
            &address,
            &is_sync_profile,
            &is_sync_live,
            &*CLIENT_INITIALIZED.read(),
            &relays_ready,
            &retry,
        ),
        move |(addr, skip_async_profile, skip_sync_live, client_initialized, relays_ready, retry_val)| {
            if skip_async_profile || skip_sync_live || !client_initialized || !relays_ready {
                return;
            }
            // Do not unmount an already-resolved viewer for the same address when
            // `relays_ready` bounces during async signer / NIP-65 restoration (unless
            // the user explicitly clicked Retry or the prior resolution errored).
            if retry_val == 0
                && resolved_address.peek().as_deref() == Some(addr.as_str())
                && !matches!(&*state.peek(), AddressState::Loading | AddressState::Error(_))
            {
                return;
            }
            let stamp = resolve_guard.bump();
            state.set(AddressState::Loading);
            spawn(async move {
                let res = resolve_address(&addr).await;
                if resolve_guard.is_stale(stamp) {
                    return;
                }
                match res {
                    Ok(resolved) => {
                        resolved_address.set(Some(addr));
                        state.set(resolved);
                    }
                    Err(e) => state.set(AddressState::Error(e)),
                }
            });
        },
    ));

    use_effect(use_reactive(&is_sync_profile, move |is_sync_profile| {
        use crate::stores::ui::back_navigation::{
            ADDRESS_CUSTOM_HEADER_ACTIVE, ADDRESS_FULL_VIEWPORT_MODE, ADDRESS_WIDE_MODE,
        };
        if is_sync_profile {
            return;
        }
        let cur_state = state.read();
        *ADDRESS_FULL_VIEWPORT_MODE.write() = matches!(&*cur_state, AddressState::LiveStream { .. });
        *ADDRESS_CUSTOM_HEADER_ACTIVE.write() = !matches!(&*cur_state, AddressState::Redirect(_));
        *ADDRESS_WIDE_MODE.write() = match &*cur_state {
            AddressState::Article { .. }
            | AddressState::Video { .. }
            | AddressState::VideoList { .. }
            | AddressState::LiveStream { .. }
            | AddressState::MusicTrack { .. }
            | AddressState::Playlist { .. }
            | AddressState::RadioStation { .. }
            | AddressState::CalendarEvent { .. }
            | AddressState::CalendarCollection { .. }
            | AddressState::AvailabilityTemplate { .. }
            | AddressState::Badge { .. }
            | AddressState::Pack { .. }
            | AddressState::Pinboard { .. }
            | AddressState::Publication { .. }
            | AddressState::PublicationSection { .. }
            | AddressState::Directory { .. }
            | AddressState::CustomNip { .. }
            | AddressState::Wiki { .. }
            | AddressState::Community { .. }
            | AddressState::Photo { .. } => true,
            #[cfg(feature = "nests")]
            AddressState::Nest { .. } => true,
            #[cfg(feature = "code_hosting")]
            AddressState::CodeRepo { .. }
            | AddressState::CodeIssue { .. }
            | AddressState::CodePull { .. }
            | AddressState::CodeSnippet { .. }
            | AddressState::CodeDiscussion { .. } => true,
            #[cfg(feature = "marketplace")]
            AddressState::ShopProduct { .. }
            | AddressState::ShopCollection { .. }
            | AddressState::ShopEventMarket { .. }
            | AddressState::Nip15Legacy { .. } => true,
            #[cfg(feature = "mostro")]
            AddressState::P2POrder { .. } => true,
            #[cfg(feature = "places")]
            AddressState::Place { .. } => true,
            _ => false,
        };
    }));

    // Zero-flash synchronous path for `npub1…` / `nprofile1…`: mount ProfileViewer
    // immediately keyed by canonical `pubkey_hex` with supplementary `relay_hints`.
    if let Some((pubkey_hex, relay_hints)) = sync_profile {
        return rsx! {
            for (pubkey_hex, relay_hints) in std::iter::once((pubkey_hex, relay_hints)) {
                ProfileViewer {
                    key: "{pubkey_hex}",
                    pubkey: pubkey_hex,
                    relay_hints,
                }
            }
        };
    }

    let client_initialized = *CLIENT_INITIALIZED.read();
    if !client_initialized {
        return rsx! {
            div { class: "min-h-screen",
                ViewerHeader { back_to: None, title: "Loading".to_string() }
                ClientInitializing {}
            }
        };
    }

    let current_state = state.cloned();
    match current_state {
        AddressState::Loading => rsx! {
            div { class: "min-h-screen flex flex-col",
                ViewerHeader { back_to: None, title: "Loading".to_string() }
                div { class: "flex-1 flex items-center justify-center p-4",
                    div { class: "text-center space-y-3",
                        div { class: "w-12 h-12 mx-auto rounded-full nb-orb-surface flex items-center justify-center text-primary",
                            SpinnerIcon { class: "w-6 h-6 animate-spin".to_string() }
                        }
                        h2 { class: "text-lg font-semibold", "Loading..." }
                        if let Some(safe_addr) = displayable_address_for_status(&address) {
                            p { class: "text-muted-foreground text-xs font-mono break-all max-w-md", "{safe_addr}" }
                        }
                    }
                }
            }
        },
        AddressState::Error(msg) => {
            let retry_nonce_sig = retry_nonce;
            let attempt = retry_nonce.current();
            rsx! {
                div { class: "min-h-screen flex flex-col",
                    ViewerHeader { back_to: None, title: "Not Found".to_string() }
                    div { class: "flex-1 flex items-center justify-center p-4",
                        div { class: "text-center max-w-md space-y-4",
                            div { class: "w-14 h-14 mx-auto rounded-full nb-orb-surface flex items-center justify-center text-destructive",
                                AlertTriangleIcon { class: "w-7 h-7".to_string() }
                            }
                            h2 { class: "text-2xl font-bold", "Not Found" }
                            p { class: "text-muted-foreground text-sm", "{msg}" }
                            if let Some(safe_addr) = displayable_address_for_status(&address) {
                                div { class: "p-3 bg-muted rounded-xl",
                                    p { class: "text-xs font-mono break-all", "{safe_addr}" }
                                }
                            }
                            if attempt > 0 {
                                p { class: "text-xs text-muted-foreground", "Attempt {attempt + 1}" }
                            }
                            div { class: "flex items-center justify-center gap-3 pt-2",
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-2 px-5 py-2.5 bg-primary hover:bg-primary/90 text-primary-foreground rounded-full text-sm font-medium transition cursor-pointer",
                                    onclick: move |_| {
                                        retry_nonce_sig.bump();
                                    },
                                    aria_label: "Retry",
                                    title: "Retry resolving from relays",
                                    RefreshIcon { class: "w-4 h-4".to_string() }
                                    span { "Retry" }
                                }
                                Link {
                                    to: Route::Home { list: String::new() },
                                    class: "inline-flex items-center gap-2 px-5 py-2.5 border border-border hover:bg-accent rounded-full text-sm font-medium transition",
                                    ArrowLeftIcon { class: "w-4 h-4".to_string() }
                                    span { "Go Home" }
                                }
                            }
                        }
                    }
                }
            }
        }
        AddressState::Redirect(route) => {
            navigator().replace(*route);
            rsx! { div { class: "min-h-screen" } }
        }
        AddressState::Profile { pubkey_hex, relay_hints } => rsx! {
            for (pubkey_hex, relay_hints) in std::iter::once((pubkey_hex, relay_hints)) {
                ProfileViewer { key: "{pubkey_hex}", pubkey: pubkey_hex, relay_hints }
            }
        },
        AddressState::Photo { photo_id } => rsx! {
            for photo_id in std::iter::once(photo_id) {
                PhotoViewer { key: "{address}", photo_id }
            }
        },
        AddressState::Video { video_id } => rsx! {
            for video_id in std::iter::once(video_id) {
                crate::routes::video_live_split::VideoViewerLazy { key: "{address}", video_id }
            }
        },
        AddressState::VideoList { naddr } => rsx! {
            for naddr in std::iter::once(naddr) {
                crate::routes::video_live_split::VideoListViewerLazy { key: "{address}", naddr }
            }
        },
        AddressState::VoiceMessage { voice_id } => rsx! {
            for voice_id in std::iter::once(voice_id) {
                crate::routes::extras_split::VoiceViewerLazy { key: "{address}", voice_id }
            }
        },
        AddressState::Note { note_id, from_voice, event } => rsx! {
            for (note_id, from_voice, event) in std::iter::once((note_id, from_voice, event)) {
                NoteViewer { key: "{address}", note_id, from_voice, prefetched_event: event.map(|e| *e) }
            }
        },
        AddressState::Poll { noteid } => rsx! {
            for noteid in std::iter::once(noteid) {
                crate::routes::extras_split::PollViewerLazy { key: "{address}", noteid }
            }
        },
        AddressState::Workout { note_id } => rsx! {
            for note_id in std::iter::once(note_id) {
                crate::routes::extras_split::WorkoutViewerLazy { key: "{address}", note_id }
            }
        },
        AddressState::Highlight { note_id, event } => rsx! {
            for (note_id, event) in std::iter::once((note_id, event)) {
                crate::routes::extras_split::HighlightViewerLazy { key: "{address}", note_id, prefetched_event: event }
            }
        },
        AddressState::ExerciseTemplate { naddr } => rsx! {
            for naddr in std::iter::once(naddr) {
                crate::routes::extras_split::ExerciseTemplateViewerLazy { key: "{address}", naddr }
            }
        },
        AddressState::LiveStream { note_id } => rsx! {
            for note_id in std::iter::once(note_id) {
                crate::routes::video_live_split::LiveStreamViewerLazy { key: "{address}", note_id }
            }
        },
        #[cfg(feature = "code_hosting")]
        AddressState::CodeIssue { note_id } => rsx! {
            for note_id in std::iter::once(note_id) {
                crate::routes::code_split::CodeIssueViewerLazy { key: "{address}", note_id }
            }
        },
        #[cfg(feature = "code_hosting")]
        AddressState::CodePull { note_id } => rsx! {
            for note_id in std::iter::once(note_id) {
                crate::routes::code_split::CodePullViewerLazy { key: "{address}", note_id }
            }
        },
        #[cfg(feature = "chess")]
        AddressState::ChessPgn { note_id } => rsx! {
            for note_id in std::iter::once(note_id) {
                crate::routes::extras_split::ChessPgnViewerLazy { key: "{address}", note_id }
            }
        },
        #[cfg(feature = "code_hosting")]
        AddressState::CodeDiscussion { note_id, event } => rsx! {
            for (note_id, event) in std::iter::once((note_id, event)) {
                crate::routes::code_split::CodeDiscussionViewerLazy { key: "{address}", note_id, prefetched_event: event }
            }
        },
        #[cfg(feature = "code_hosting")]
        AddressState::CodeSnippet { note_id } => rsx! {
            for note_id in std::iter::once(note_id) {
                crate::routes::code_split::CodeSnippetViewerLazy { key: "{address}", note_id }
            }
        },
        AddressState::Article { naddr } => rsx! {
            for naddr in std::iter::once(naddr) {
                crate::routes::knowledge_base_split::ArticleViewerLazy { key: "{address}", naddr }
            }
        },
        AddressState::LongForm { naddr } => rsx! {
            for naddr in std::iter::once(naddr) {
                LongFormResolver { key: "{address}", naddr }
            }
        },
        #[cfg(feature = "code_hosting")]
        AddressState::CodeRepo { naddr } => rsx! {
            for naddr in std::iter::once(naddr) {
                crate::routes::code_split::CodeRepoViewerLazy { key: "{address}", naddr }
            }
        },
        AddressState::Badge { naddr } => rsx! {
            for naddr in std::iter::once(naddr) {
                crate::routes::extras_split::BadgeViewerLazy { key: "{address}", naddr }
            }
        },
        AddressState::EmojiPack { naddr } => rsx! {
            for naddr in std::iter::once(naddr) {
                crate::routes::extras_split::EmojiPackViewerLazy { key: "{address}", naddr }
            }
        },
        AddressState::Pack { naddr } => rsx! {
            for naddr in std::iter::once(naddr) {
                crate::routes::extras_split::PackViewerLazy { key: "{address}", naddr }
            }
        },
        AddressState::Pinboard { naddr } => rsx! {
            for naddr in std::iter::once(naddr) {
                crate::routes::extras_split::PinboardViewerLazy { key: "{address}", naddr }
            }
        },
        AddressState::WebBookmark { naddr } => rsx! {
            for naddr in std::iter::once(naddr) {
                crate::routes::extras_split::WebBookmarkViewerLazy { key: "{address}", naddr }
            }
        },
        AddressState::Publication { naddr } => rsx! {
            for naddr in std::iter::once(naddr) {
                crate::routes::knowledge_base_split::PublicationViewerLazy { key: "{address}", naddr }
            }
        },
        AddressState::PublicationSection { naddr } => rsx! {
            for naddr in std::iter::once(naddr) {
                crate::routes::knowledge_base_split::PublicationSectionViewerLazy { key: "{address}", naddr }
            }
        },
        AddressState::Directory { naddr } => rsx! {
            for naddr in std::iter::once(naddr) {
                crate::routes::knowledge_base_split::DirectoryViewerLazy { key: "{address}", naddr }
            }
        },
        AddressState::CalendarEvent { naddr, from } => rsx! {
            for (naddr, from) in std::iter::once((naddr, from)) {
                crate::routes::events_places_split::CalendarEventViewerLazy { key: "{address}", naddr, from }
            }
        },
        AddressState::CalendarCollection { naddr } => rsx! {
            for naddr in std::iter::once(naddr) {
                crate::routes::events_places_split::CalendarCollectionViewerLazy { key: "{address}", naddr }
            }
        },
        AddressState::AvailabilityTemplate { naddr } => rsx! {
            for naddr in std::iter::once(naddr) {
                crate::routes::events_places_split::AvailabilityViewerLazy { key: "{address}", naddr }
            }
        },
        #[cfg(feature = "marketplace")]
        AddressState::ShopProduct { naddr } => rsx! {
            for naddr in std::iter::once(naddr) {
                crate::routes::shop_split::ShopProductViewerLazy { key: "{address}", naddr }
            }
        },
        #[cfg(feature = "marketplace")]
        AddressState::ShopCollection { naddr } => rsx! {
            for naddr in std::iter::once(naddr) {
                crate::routes::shop_split::ShopCollectionViewerLazy { key: "{address}", naddr }
            }
        },
        #[cfg(feature = "marketplace")]
        AddressState::ShopEventMarket { naddr } => rsx! {
            for naddr in std::iter::once(naddr) {
                crate::routes::shop_split::ShopEventDetail { key: "{address}", naddr }
            }
        },
        #[cfg(feature = "marketplace")]
        AddressState::Nip15Legacy { naddr, kind } => {
            if kind == nostrblue_protocol::nip15::KIND_STALL {
                rsx! {
                    for naddr in std::iter::once(naddr) {
                        crate::routes::shop_split::ShopLegacyStall { key: "{address}", naddr }
                    }
                }
            } else {
                rsx! {
                    for naddr in std::iter::once(naddr) {
                        crate::routes::shop_split::Nip15AddressViewerLazy { key: "{address}", naddr, kind }
                    }
                }
            }
        }
        #[cfg(feature = "nests")]
        AddressState::Nest { naddr } => rsx! {
            for naddr in std::iter::once(naddr) {
                crate::routes::extras_split::NestViewerLazy { key: "{address}", naddr }
            }
        },
        AddressState::Community { naddr } => rsx! {
            for naddr in std::iter::once(naddr) {
                crate::routes::social_spaces_split::CommunityViewerLazy { key: "{address}", naddr }
            }
        },
        #[cfg(feature = "podcasts")]
        AddressState::PodcastNostr { naddr } => rsx! {
            for naddr in std::iter::once(naddr) {
                crate::routes::audio_split::PodcastNostrViewerLazy { key: "{address}", naddr }
            }
        },
        #[cfg(feature = "podcasts")]
        AddressState::PodcastEpisode { naddr } => rsx! {
            for naddr in std::iter::once(naddr) {
                crate::routes::audio_split::PodcastEpisodeViewerLazy { key: "{address}", naddr }
            }
        },
        AddressState::Playlist { naddr } => rsx! {
            for naddr in std::iter::once(naddr) {
                crate::routes::audio_split::PlaylistViewerLazy { key: "{address}", naddr }
            }
        },
        AddressState::BookmarkSet { naddr } => rsx! {
            for naddr in std::iter::once(naddr) {
                BookmarkSetViewer { key: "{address}", naddr }
            }
        },
        AddressState::Citation { naddr } => rsx! {
            for naddr in std::iter::once(naddr) {
                crate::routes::knowledge_base_split::CitationViewerLazy { key: "{address}", naddr }
            }
        },
        #[cfg(feature = "mostro")]
        AddressState::P2POrder { naddr } => rsx! {
            for naddr in std::iter::once(naddr) {
                crate::routes::mostro_split::P2POrderViewerLazy { key: "{address}", naddr }
            }
        },
        AddressState::Recipe { naddr } => rsx! {
            for naddr in std::iter::once(naddr) {
                crate::routes::extras_split::RecipeViewerLazy { key: "{address}", naddr }
            }
        },
        AddressState::RadioStation { naddr } => rsx! {
            for naddr in std::iter::once(naddr) {
                crate::routes::audio_split::RadioViewerLazy { key: "{address}", naddr }
            }
        },
        AddressState::MusicTrack { track_id } => rsx! {
            for track_id in std::iter::once(track_id) {
                crate::routes::audio_split::MusicTrackViewerLazy { key: "{address}", track_id }
            }
        },
        AddressState::Wiki { npub, identifier, naddr } => rsx! {
            for (npub, identifier, naddr) in std::iter::once((npub, identifier, naddr)) {
                crate::routes::knowledge_base_split::WikiViewerLazy { key: "{address}", npub, identifier, naddr }
            }
        },
        #[cfg(feature = "places")]
        AddressState::Place { naddr } => rsx! {
            for naddr in std::iter::once(naddr) {
                crate::routes::events_places_split::PlaceViewerLazy { key: "{address}", naddr }
            }
        },
        AddressState::CustomNip { naddr } => rsx! {
            for naddr in std::iter::once(naddr) {
                crate::routes::knowledge_base_split::NipDetail { key: "{address}", nip_id: naddr }
            }
        },
        AddressState::Attestation { naddr } => rsx! {
            for naddr in std::iter::once(naddr) {
                crate::routes::extras_split::AttestationViewerLazy { key: "{address}", naddr }
            }
        },
        AddressState::EntityRating { naddr } => rsx! {
            for naddr in std::iter::once(naddr) {
                EntityRatingAddressView { key: "{address}", naddr }
            }
        },
        AddressState::Nsite { address: site_addr } => rsx! {
            div { class: "min-h-screen",
                ViewerHeader {
                    back_to: Some(Route::SitesHome {}),
                    back_label: "Sites".to_string(),
                    title: "Site".to_string(),
                }
                div { class: "max-w-2xl mx-auto px-4 py-6",
                    for site_addr in std::iter::once(site_addr) {
                        crate::components::NsiteAddressCard {
                            key: "{site_addr}",
                            address: site_addr,
                            show_files_preview: true,
                        }
                    }
                }
            }
        },
    }
}

/// Resolves a kind 30023 naddr whose event is not yet in the local DB (cold
/// link). Fetches it — the relay pool persists received events, so the final
/// viewer's own fetch is an instant DB hit — then renders RecipeViewer or
/// ArticleViewer based on the event's t tags. Fetch failures fall through to
/// ArticleViewer so its not-found UI stays authoritative.
#[component]
fn LongFormResolver(naddr: String) -> Element {
    let mut resolved: Signal<Option<AddressState>> = use_signal(|| None);
    let generation = use_stale_guard();

    use_effect(use_reactive!(|naddr| {
        let current_gen = generation.bump();
        let naddr_str = naddr.clone();
        spawn(async move {
            let state = match crate::utils::nips::nip19::parse_naddr(&naddr_str) {
                Ok(parsed) => {
                    match crate::stores::nostr_client::fetch_event_by_coordinate_with_relays(
                        parsed.kind,
                        parsed.pubkey,
                        parsed.identifier,
                        parsed.relay_hints,
                    )
                    .await
                    {
                        Ok(Some(event)) => {
                            if crate::utils::recipe::is_recipe_event(&event) {
                                AddressState::Recipe { naddr: naddr_str.clone() }
                            } else {
                                #[cfg(feature = "code_hosting")]
                                if is_code_discussion_long_form(&event) {
                                    AddressState::CodeDiscussion {
                                        note_id: event.id.to_hex(),
                                        event: Some(Box::new(event)),
                                    }
                                } else {
                                    AddressState::Article { naddr: naddr_str.clone() }
                                }
                                #[cfg(not(feature = "code_hosting"))]
                                {
                                    AddressState::Article { naddr: naddr_str.clone() }
                                }
                            }
                        }
                        _ => AddressState::Article { naddr: naddr_str.clone() },
                    }
                }
                Err(_) => AddressState::Article { naddr: naddr_str.clone() },
            };
            if generation.current() == current_gen {
                resolved.set(Some(state));
            }
        });
    }));

    match resolved.cloned() {
        Some(AddressState::Recipe { naddr }) => {
            rsx! { crate::routes::extras_split::RecipeViewerLazy { naddr } }
        }
        #[cfg(feature = "code_hosting")]
        Some(AddressState::CodeDiscussion { note_id, event }) => {
            rsx! { crate::routes::code_split::CodeDiscussionViewerLazy { note_id, prefetched_event: event } }
        }
        Some(_) => {
            rsx! { crate::routes::knowledge_base_split::ArticleViewerLazy { naddr } }
        }
        None => rsx! {
            div { class: "min-h-dynamic-screen flex flex-col",
                ViewerHeader { back_to: None, title: "Resolving".to_string() }
                div { class: "flex-1 flex items-center justify-center p-4",
                    div { class: "text-center space-y-3",
                        div { class: "w-12 h-12 mx-auto rounded-full nb-orb-surface flex items-center justify-center text-primary",
                            SpinnerIcon { class: "w-6 h-6 animate-spin".to_string() }
                        }
                        h2 { class: "text-lg font-semibold", "Resolving content type..." }
                        p { class: "text-muted-foreground text-xs font-mono break-all max-w-md", "{naddr}" }
                    }
                }
            }
        },
    }
}

#[derive(Clone, PartialEq)]
enum AddressState {
    Loading,
    Error(String),
    Redirect(Box<Route>),
    Profile { pubkey_hex: String, relay_hints: Vec<String> },
    Photo { photo_id: String },
    Video { video_id: String },
    VideoList { naddr: String },
    VoiceMessage { voice_id: String },
    Note { note_id: String, from_voice: Option<String>, event: Option<Box<nostr::event::Event>> },
    Poll { noteid: String },
    /// NIP-101e workout record (kind 1301).
    Workout { note_id: String },
    /// NIP-84 highlight (kind 9802).
    Highlight { note_id: String, event: Option<Box<nostr::event::Event>> },
    /// NIP-101e exercise template (kind 33401).
    ExerciseTemplate { naddr: String },
    LiveStream { note_id: String },
    #[cfg(feature = "code_hosting")]
    CodeIssue { note_id: String },
    #[cfg(feature = "code_hosting")]
    CodePull { note_id: String },
    #[cfg(feature = "code_hosting")]
    CodeDiscussion { note_id: String, event: Option<Box<nostr::event::Event>> },
    #[cfg(feature = "code_hosting")]
    CodeSnippet { note_id: String },
    Article { naddr: String },
    /// Kind 30023 whose Recipe/Article discrimination requires fetching the
    /// event (cold visit, not in the local DB).
    LongForm { naddr: String },
    #[cfg(feature = "code_hosting")]
    CodeRepo { naddr: String },
    Badge { naddr: String },
    EmojiPack { naddr: String },
    Pack { naddr: String },
    Pinboard { naddr: String },
    /// NIP-B0 web bookmark (kind 39701), referenced via nevent or naddr.
    WebBookmark { naddr: String },
    Publication { naddr: String },
    /// NKBIP-01 standalone section (kind 30041).
    PublicationSection { naddr: String },
    /// NKBIP-04 public/private directory (kind 30045).
    Directory { naddr: String },
    CalendarEvent { naddr: String, from: Option<String> },
    CalendarCollection { naddr: String },
    AvailabilityTemplate { naddr: String },
    #[cfg(feature = "chess")]
    ChessPgn { note_id: String },
    #[cfg(feature = "marketplace")]
    ShopProduct { naddr: String },
    #[cfg(feature = "marketplace")]
    ShopCollection { naddr: String },
    #[cfg(feature = "marketplace")]
    ShopEventMarket { naddr: String },
    #[cfg(feature = "marketplace")]
    Nip15Legacy { naddr: String, kind: u16 },
    #[cfg(feature = "nests")]
    Nest { naddr: String },
    /// NIP-51 named list (kinds 30000–30004), referenced via naddr or
    /// nevent. Bookmark sets (30003) may be playlist-shaped.
    BookmarkSet { naddr: String },
    #[cfg(feature = "podcasts")]
    PodcastNostr { naddr: String },
    #[cfg(feature = "podcasts")]
    PodcastEpisode { naddr: String },
    Playlist { naddr: String },
    Citation { naddr: String },
    #[cfg(feature = "mostro")]
    P2POrder { naddr: String },
    Recipe { naddr: String },
    RadioStation { naddr: String },
    MusicTrack { track_id: String },
    Community { naddr: String },
    Wiki { npub: String, identifier: String, naddr: Option<String> },
    #[cfg(feature = "places")]
    Place { naddr: String },
    CustomNip { naddr: String },
    Attestation { naddr: String },
    EntityRating { naddr: String },
    Nsite { address: String },
}

/// Extract optional `?invite=<code>` query parameter from a trailing query
/// suffix inside `address`, the one-shot `PENDING_GROUP_INVITE` handoff
/// (populated from cold-boot Web URLs and Android/Desktop/in-app deep links),
/// or (on Web) `window.location.search`.
fn extract_invite_code(address: &str) -> (&str, Option<String>) {
    if let Some((base, query)) = address.split_once('?') {
        for pair in query.split('&') {
            if let Some((k, v)) = pair.split_once('=')
                && k == "invite"
                && !v.trim().is_empty()
            {
                let decoded = urlencoding::decode(v)
                    .map(|c| c.into_owned())
                    .unwrap_or_else(|_| v.to_string());
                if !decoded.trim().is_empty() {
                    return (base, Some(decoded.trim().to_string()));
                }
            }
        }
        return (base, nostrblue_core::stores::ui::take_pending_group_invite(base));
    }
    if let Some(pending) = nostrblue_core::stores::ui::take_pending_group_invite(address) {
        return (address, Some(pending));
    }
    #[cfg(feature = "web")]
    if let Some(search) = web_sys::window()
        .and_then(|w| w.location().search().ok())
    {
        let params = nostrblue_protocol::deep_links::parse_raw_query_string(&search);
        if let Some(v) = params.get("invite")
            && !v.trim().is_empty()
        {
            return (address, Some(v.trim().to_string()));
        }
    }
    (address, None)
}

fn is_private_key_address(address: &str) -> bool {
    let (raw_clean, _) = address.split_once('?').unwrap_or((address, ""));
    let clean = nostrblue_protocol::deep_links::without_any_nostr_scheme(raw_clean)
        .trim_start_matches('/');
    let lower = clean.to_ascii_lowercase();
    lower.starts_with("nsec")
        || lower.starts_with("ncryptsec")
        || nostrblue_protocol::deep_links::contains_private_key_material(address)
}

fn displayable_address_for_status(address: &str) -> Option<&str> {
    if is_private_key_address(address) {
        None
    } else {
        Some(address)
    }
}

async fn resolve_address(address: &str) -> std::result::Result<AddressState, String> {
    let (raw_clean, invite_code) = extract_invite_code(address);
    let clean_address = nostrblue_protocol::deep_links::without_any_nostr_scheme(raw_clean);
    let lower_clean = clean_address.to_ascii_lowercase();
    if lower_clean.starts_with("nsec") || lower_clean.starts_with("ncryptsec") {
        return Err(
            "🔒 This is a private key! Never share it or paste it into websites.".to_string(),
        );
    }

    if lower_clean.starts_with("nrelay") {
        return Err("Relay URLs (nrelay) are not yet supported.".to_string());
    }

    match Nip19::from_bech32(clean_address) {
        Ok(nip19) => dispatch_nip19(nip19, clean_address, invite_code).await,
        Err(bech32_err) => {
            if clean_address.len() == 64
                && let Ok(event_id) = EventId::from_hex(clean_address)
            {
                let id_str = event_id.to_bech32().unwrap_or_else(|_| event_id.to_hex());
                return dispatch_event_by_kind(event_id, None, &id_str).await;
            }
            dispatch_raw_coordinate(clean_address, bech32_err, invite_code).await
        }
    }
}

async fn dispatch_nip19(
    nip19: Nip19,
    address: &str,
    invite_code: Option<String>,
) -> std::result::Result<AddressState, String> {
    match nip19 {
        Nip19::Pubkey(pubkey) => {
            Ok(AddressState::Profile {
                pubkey_hex: pubkey.to_hex(),
                relay_hints: Vec::new(),
            })
        }
        Nip19::Profile(profile) => {
            let urls: Vec<String> = profile.relays.iter().map(|r| r.to_string()).collect();
            if !urls.is_empty() {
                crate::stores::relay::coverage::record_relay_hints(
                    &profile.public_key.to_hex(),
                    &urls,
                );
            }
            Ok(AddressState::Profile {
                pubkey_hex: profile.public_key.to_hex(),
                relay_hints: urls,
            })
        }
        Nip19::EventId(event_id) => {
            let id_str = event_id.to_bech32().unwrap_or_else(|_| event_id.to_hex());
            dispatch_event_by_kind(event_id, None, &id_str).await
        }
        Nip19::Event(nevent) => {
            if !nevent.relays.is_empty() {
                let urls: Vec<String> = nevent.relays.iter().map(|r| r.to_string()).collect();
                crate::stores::relay::hint_index::record_event_hints(&nevent.event_id, &urls);
                if let Some(author) = &nevent.author {
                    crate::stores::relay::coverage::record_relay_hints(
                        &author.to_hex(),
                        &urls,
                    );
                }
            }
            let id_str = nevent.to_bech32().unwrap_or_else(|_| nevent.event_id.to_hex());
            dispatch_event_by_kind(nevent.event_id, nevent.kind, &id_str).await
        }
        Nip19::Coordinate(coord) => {
            if !coord.relays.is_empty() {
                let urls: Vec<String> = coord.relays.iter().map(|r| r.to_string()).collect();
                let coord_str = format!(
                    "{}:{}:{}",
                    coord.coordinate.kind.as_u16(),
                    coord.coordinate.public_key.to_hex(),
                    coord.coordinate.identifier
                );
                crate::stores::relay::hint_index::record_coordinate_hints(&coord_str, &urls);
            }
            let kind = coord.coordinate.kind.as_u16();
            let naddr = address.to_string();
            dispatch_naddr(kind, naddr, &coord, invite_code).await
        }
        Nip19::Secret(_) => {
            Err("🔒 Private key detected. Keep it safe!".to_string())
        }
        Nip19::EncryptedSecret(_) => {
            Err("🔐 Encrypted private key. Import it safely via Settings.".to_string())
        }
    }
}

async fn dispatch_raw_coordinate(
    address: &str,
    bech32_err: nostr::error::Error,
    invite_code: Option<String>,
) -> std::result::Result<AddressState, String> {
    match crate::utils::nips::nip19::parse_naddr(address) {
        Ok(parsed) => {
            let pubkey = PublicKey::from_hex(&parsed.pubkey)
                .map_err(|e| format!("Invalid pubkey in coordinate: {}", e))?;
            let coord = Coordinate::new(Kind::from(parsed.kind), pubkey)
                .identifier(parsed.identifier);
            // Normalize to a bech32 naddr: downstream viewers (and share
            // links built from them) expect `naddr1…`, not a raw
            // `kind:pubkey:d` coordinate — a raw fallback produces
            // unresolvable links.
            let naddr = coord
                .to_bech32()
                .unwrap_or_else(|_| address.to_string());
            let nip19_coord = Nip19Coordinate::new(coord, vec![]);
            dispatch_naddr(parsed.kind, naddr, &nip19_coord, invite_code).await
        }
        Err(_) => Err(format!(
            "Failed to decode '{}': {}",
            nostrblue_protocol::format::safe_slice(address, 20),
            bech32_err
        )),
    }
}

async fn dispatch_naddr(
    kind: u16,
    naddr: String,
    coord: &Nip19Coordinate,
    invite_code: Option<String>,
) -> std::result::Result<AddressState, String> {
    match kind {
        30009 => Ok(AddressState::Badge { naddr }),
        30023 => dispatch_long_form(naddr, coord).await,
        30040 => Ok(AddressState::Publication { naddr }),
        30041 => Ok(AddressState::PublicationSection { naddr }),
        30045 => Ok(AddressState::Directory { naddr }),
        #[cfg(feature = "podcasts")]
        30054 => Ok(AddressState::PodcastEpisode { naddr }),
        #[cfg(feature = "podcasts")]
        30078 => Ok(AddressState::PodcastNostr { naddr }),
        // NIP-F4 podcast metadata (replaceable kind 10154, empty d-tag naddr)
        #[cfg(feature = "podcasts")]
        10154 => Ok(AddressState::PodcastNostr { naddr }),
        30311 => Ok(AddressState::LiveStream { note_id: naddr }),
        #[cfg(feature = "nests")]
        30312 => Ok(AddressState::Nest { naddr }),
        #[cfg(feature = "marketplace")]
        30402 => Ok(AddressState::ShopProduct { naddr }),
        #[cfg(feature = "marketplace")]
        30405 => Ok(AddressState::ShopCollection { naddr }),
        #[cfg(feature = "marketplace")]
        30409 => Ok(AddressState::ShopEventMarket { naddr }),
        #[cfg(feature = "marketplace")]
        30017..=30020 => Ok(AddressState::Nip15Legacy { naddr, kind }),
        #[cfg(feature = "code_hosting")]
        30617 => Ok(AddressState::CodeRepo { naddr }),
        #[cfg(feature = "code_hosting")]
        30618 => {
            // NIP-34 Repository State (kind 30618) shares `(pubkey, d)` with
            // its Kind 30617 Repository Announcement; route to the repo viewer.
            let repo_coord = Coordinate::new(
                Kind::GitRepoAnnouncement,
                coord.coordinate.public_key,
            )
            .identifier(coord.coordinate.identifier.clone());
            let repo_nip19 = Nip19Coordinate::new(repo_coord, coord.relays.clone());
            let repo_naddr = repo_nip19
                .to_bech32()
                .unwrap_or(naddr);
            Ok(AddressState::CodeRepo { naddr: repo_naddr })
        }
        30818 => {
            let npub = coord
                .coordinate
                .public_key
                .to_bech32()
                .unwrap_or_else(|_| coord.coordinate.public_key.to_hex());
            let identifier = coord.coordinate.identifier.to_string();
            Ok(AddressState::Wiki {
                npub,
                identifier,
                naddr: Some(naddr),
            })
        }
        30030 => Ok(AddressState::EmojiPack { naddr }),
        31922 | 31923 => Ok(AddressState::CalendarEvent { naddr, from: None }),
        31924 => Ok(AddressState::CalendarCollection { naddr }),
        31926 => Ok(AddressState::AvailabilityTemplate { naddr }),
        31925 => {
            // Resolve an RSVP naddr to its target calendar event when available.
            let relay_hints: Vec<String> = coord.relays.iter().map(|r| r.to_string()).collect();
            if let Ok(Some(ev)) = crate::stores::nostr_client::fetch_event_by_coordinate_with_relays(
                31925,
                coord.coordinate.public_key.to_hex(),
                coord.coordinate.identifier.to_string(),
                relay_hints,
            )
            .await
                && let Ok(rsvp) = crate::utils::nip52::parse_calendar_rsvp(&ev)
                && let Ok(target_coord) = Coordinate::parse(&rsvp.event_coordinate)
                && let Ok(target_naddr) = target_coord.to_bech32()
            {
                return Ok(AddressState::CalendarEvent {
                    naddr: target_naddr,
                    from: None,
                });
            }
            Err("Calendar RSVP not found or target event unavailable.".to_string())
        }
        30313 => Ok(AddressState::CalendarEvent { naddr, from: None }),
        31237 => Ok(AddressState::RadioStation { naddr }),
        // NIP-51 named lists: bookmark sets (30003) may carry music
        // playlists (`t: playlist` + a-tags to kind 36787) — the viewer
        // fetches and branches on shape.
        30000..=30004 => Ok(AddressState::BookmarkSet { naddr }),
        30005 => Ok(AddressState::VideoList { naddr }),
        34139 => Ok(AddressState::Playlist { naddr }),
        34235 | 34236 => Ok(AddressState::Video { video_id: naddr }),
        36787 => Ok(AddressState::MusicTrack { track_id: naddr }),
        30067 => Ok(AddressState::Pinboard { naddr }),
        // NIP-B0 web bookmark — instant dispatch; the viewer fetches by
        // coordinate (DB-first) itself.
        39701 => Ok(AddressState::WebBookmark { naddr }),
        30817 => Ok(AddressState::CustomNip { naddr }),
        31871 | 31872 | 31873 | 31874 | 11871 | 30392..=30395 => {
            Ok(AddressState::Attestation { naddr })
        }
        34259 => Ok(AddressState::EntityRating { naddr }),
        15128 | 35128 | 5128 | 15129 | 35129 | 5129 => Ok(AddressState::Nsite { address: naddr }),
        #[cfg(feature = "mostro")]
        38383 => Ok(AddressState::P2POrder { naddr }),
        39000 => {
            let group_id = coord.coordinate.identifier.trim().to_string();
            let relay_url = coord
                .relays
                .first()
                .map(|r| r.to_string())
                .unwrap_or_else(|| "wss://groups.0xchat.com".to_string());
            if group_id.is_empty() {
                return Err("Group link is missing a group ID".to_string());
            }
            let encoded_relay = {
                use base64::Engine as _;
                base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(relay_url.as_bytes())
            };
            Ok(AddressState::Redirect(Box::new(Route::GroupDetail {
                encoded_relay,
                group_id,
                invite: invite_code,
            })))
        }
        39089 => Ok(AddressState::Pack { naddr }),
        34550 => Ok(AddressState::Community { naddr }),
        #[cfg(feature = "places")]
        37515 => Ok(AddressState::Place { naddr }),
        33401 | 33402 => Ok(AddressState::ExerciseTemplate { naddr }),
        _ => Err(format!(
            "Addressable event kind {} ({}) is not yet supported.",
            kind,
            content_label_for_kind(kind)
        )),
    }
}

fn is_recipe_identifier(identifier: &str) -> bool {
    identifier.starts_with("recipe:") || identifier.contains("nostrcooking")
}

/// Dispatch a kind 30023 naddr to Recipe or Article.
///
/// Recipes are kind 30023 events carrying a `nostrcooking`/`zapcooking` `t`
/// tag (see `is_recipe_event`); the d-tag alone cannot distinguish them from
/// plain NIP-23 articles, and an naddr carries only kind+pubkey+identifier:
/// 1. Identifiers that unambiguously denote recipes dispatch instantly.
/// 2. Otherwise consult the local DB by coordinate (instant; covers in-app
///    navigation since viewed events are already persisted).
/// 3. On a DB miss (cold link), defer to `LongFormResolver`.
async fn dispatch_long_form(
    naddr: String,
    coord: &Nip19Coordinate,
) -> std::result::Result<AddressState, String> {
    let identifier = coord.coordinate.identifier.as_str();
    if is_recipe_identifier(identifier) {
        return Ok(AddressState::Recipe { naddr });
    }
    if let Some(client) = crate::stores::nostr_client::get_client() {
        let filter = Filter::new()
            .kind(Kind::LongFormTextNote)
            .author(coord.coordinate.public_key)
            .identifier(identifier.to_string())
            .limit(1);
        if let Ok(events) = client.database().query(filter).await
            && let Some(event) = events.into_iter().next() {
                return Ok(long_form_state_for_event(&event, naddr));
            }
    }
    Ok(AddressState::LongForm { naddr })
}

#[cfg(feature = "code_hosting")]
fn is_code_discussion_long_form(event: &nostr::event::Event) -> bool {
    event.tags.iter().any(|t| {
        let s = t.as_slice();
        s.first().map(|k| k.as_str()) == Some("a")
            && s.get(1).is_some_and(|v| v.starts_with("30617:"))
    })
}

/// Decide Recipe, Repo Discussion, or Article for an in-hand kind 30023 event.
fn long_form_state_for_event(event: &nostr::event::Event, naddr: String) -> AddressState {
    if crate::utils::recipe::is_recipe_event(event) {
        return AddressState::Recipe { naddr };
    }
    #[cfg(feature = "code_hosting")]
    if is_code_discussion_long_form(event) {
        return AddressState::CodeDiscussion {
            note_id: event.id.to_hex(),
            event: Some(Box::new(event.clone())),
        };
    }
    AddressState::Article { naddr }
}

async fn dispatch_event_by_kind(
    event_id: EventId,
    known_kind: Option<Kind>,
    id_str: &str,
) -> std::result::Result<AddressState, String> {
    // 0ms in-memory reactive entity cache hit (avoids DB + network when navigating
    // from any feed card or mention).
    if let Some(cached) = crate::stores::event_cache::peek_note(&event_id) {
        let ev = (*cached.event).clone();
        return dispatch_by_event_kind(ev.kind.as_u16(), id_str, Some(ev));
    }

    // Always try the DB first (cheap primary-key lookup). This catches events
    // that were already persisted via feeds/the sidebar even when the nevent
    // carried a kind hint, so the detail view gets a prefetched event instead
    // of re-fetching cold.
    if let Some(client) = crate::stores::nostr_client::get_client()
        && let Ok(Some(event)) = client.database().event_by_id(&event_id).await {
            return dispatch_by_event_kind(event.kind.as_u16(), id_str, Some(event));
        }

    // DB miss. If we know the kind, render the appropriate viewer immediately;
    // it will fetch the event itself — EXCEPT addressable kinds whose viewers
    // require a rebuilt `naddr` coordinate (or recipe/RSVP discrimination),
    // which we resolve here with full `nevent` relay/author hints preserved.
    if let Some(kind) = known_kind {
        let needs_event_for_coordinate = matches!(
            kind.as_u16(),
            30005
                | 30023
                | 30040
                | 30041
                | 30045
                | 30617
                | 30618
                | 30817
                | 30818
                | 31922
                | 31923
                | 30313
                | 31924
                | 31925
                | 31926
                | 30312
                | 39701
        );
        if needs_event_for_coordinate
            && let Some(parsed) = parse_event_id(id_str)
        {
            return match fetch_event_targeted(parsed, std::time::Duration::from_secs(12)).await {
                Ok(Some(event)) => {
                    dispatch_by_event_kind(event.kind.as_u16(), id_str, Some(event))
                }
                Ok(None) => Err("Event not found".to_string()),
                Err(e) => Err(e),
            };
        }
        return dispatch_by_event_kind(kind.as_u16(), id_str, None);
    }

    // Unknown kind: discover via a targeted relay fetch preserving full `id_str`
    // relay & author hints.
    if let Some(parsed) = parse_event_id(id_str) {
        match fetch_event_targeted(parsed, std::time::Duration::from_secs(12)).await {
            Ok(Some(event)) => {
                let kind = event.kind.as_u16();
                dispatch_by_event_kind(kind, id_str, Some(event))
            }
            Ok(None) => Err("Event not found".to_string()),
            Err(e) => Err(e),
        }
    } else {
        Ok(AddressState::Note {
            note_id: id_str.to_string(),
            from_voice: None,
            event: None,
        })
    }
}

fn dispatch_by_event_kind(
    kind: u16,
    id_str: &str,
    event: Option<nostr::event::Event>,
) -> std::result::Result<AddressState, String> {
    // Seed `event_cache` so every downstream viewer gets a 0ms hit via
    // `use_viewer_event` / `event_cache::peek_*` without re-fetching.
    if let Some(ref ev) = event {
        crate::stores::event_cache::ingest_event(ev);
    }
    match kind {
        1 | 6 | 1059 | 1111 => Ok(AddressState::Note {
            note_id: id_str.to_string(),
            from_voice: None,
            event: event.map(Box::new),
        }),
        20 => Ok(AddressState::Photo {
            photo_id: id_str.to_string(),
        }),
        21 | 22 | 34235 | 34236 => Ok(AddressState::Video {
            video_id: id_str.to_string(),
        }),
        40 => Ok(AddressState::Redirect(Box::new(Route::ChatDetail {
            channel_id: id_str.to_string(),
        }))),
        30005 => match event {
            Some(ev) => {
                let identifier = ev.tags.identifier().unwrap_or_default().to_string();
                let naddr = Coordinate::new(Kind::from(30005u16), ev.pubkey)
                    .identifier(identifier)
                    .to_bech32()
                    .unwrap_or_else(|_| id_str.to_string());
                Ok(AddressState::VideoList { naddr })
            }
            None => Ok(AddressState::Note {
                note_id: id_str.to_string(),
                from_voice: None,
                event: None,
            }),
        },
        15128 | 35128 | 5128 | 15129 | 35129 | 5129 => {
            let site_addr = event
                .as_ref()
                .and_then(nostrblue_protocol::nsite::parse_manifest_event)
                .map(|m| m.target().to_route_address())
                .unwrap_or_else(|| id_str.to_string());
            Ok(AddressState::Nsite { address: site_addr })
        }
        1222 | 1244 => Ok(AddressState::VoiceMessage {
            voice_id: id_str.to_string(),
        }),
        1068 | crate::utils::nips::zap_poll::KIND_ZAP_POLL => Ok(AddressState::Poll {
            noteid: id_str.to_string(),
        }),
        1301 => Ok(AddressState::Workout {
            note_id: id_str.to_string(),
        }),
        9802 => Ok(AddressState::Highlight {
            note_id: id_str.to_string(),
            event: event.map(Box::new),
        }),
        #[cfg(feature = "code_hosting")]
        1337 => Ok(AddressState::CodeSnippet {
            note_id: id_str.to_string(),
        }),
        #[cfg(feature = "code_hosting")]
        1621 => Ok(AddressState::CodeIssue {
            note_id: id_str.to_string(),
        }),
        #[cfg(feature = "code_hosting")]
        1617 | 1618 => Ok(AddressState::CodePull {
            note_id: id_str.to_string(),
        }),
        #[cfg(feature = "code_hosting")]
        9805 => Ok(AddressState::CodeDiscussion {
            note_id: id_str.to_string(),
            event: event.map(Box::new),
        }),
        #[cfg(feature = "code_hosting")]
        30617 | 30618 => match event {
            Some(ev) => {
                let identifier = ev.tags.identifier().unwrap_or_default().to_string();
                let naddr = Coordinate::new(Kind::GitRepoAnnouncement, ev.pubkey)
                    .identifier(identifier)
                    .to_bech32()
                    .unwrap_or_else(|_| id_str.to_string());
                Ok(AddressState::CodeRepo { naddr })
            }
            None => Ok(AddressState::Note {
                note_id: id_str.to_string(),
                from_voice: None,
                event: None,
            }),
        },
        #[cfg(feature = "chess")]
        64 => Ok(AddressState::ChessPgn {
            note_id: id_str.to_string(),
        }),
        36787 => Ok(AddressState::MusicTrack {
            track_id: id_str.to_string(),
        }),
        // NIP-23 long-form (and nostr.cooking recipes, also kind 30023).
        // Recipe vs plain article is decided by the event's t tags; the naddr
        // is rebuilt from the coordinate since nevents reference the event id,
        // not the d-tag.
        30023 => match event {
            Some(event) => {
                let identifier = event.tags.identifier().unwrap_or_default().to_string();
                let naddr = Coordinate::new(Kind::LongFormTextNote, event.pubkey)
                    .identifier(identifier)
                    .to_bech32()
                    .unwrap_or_else(|_| id_str.to_string());
                Ok(long_form_state_for_event(&event, naddr))
            }
            None => Ok(AddressState::Note {
                note_id: id_str.to_string(),
                from_voice: None,
                event: None,
            }),
        },
        30040 => match event {
            Some(ev) => {
                let identifier = ev.tags.identifier().unwrap_or_default().to_string();
                let naddr = Coordinate::new(Kind::Custom(30040), ev.pubkey)
                    .identifier(identifier)
                    .to_bech32()
                    .unwrap_or_else(|_| id_str.to_string());
                Ok(AddressState::Publication { naddr })
            }
            None => Ok(AddressState::Note {
                note_id: id_str.to_string(),
                from_voice: None,
                event: None,
            }),
        },
        30041 => match event {
            Some(ev) => {
                let identifier = ev.tags.identifier().unwrap_or_default().to_string();
                let naddr = Coordinate::new(Kind::Custom(30041), ev.pubkey)
                    .identifier(identifier)
                    .to_bech32()
                    .unwrap_or_else(|_| id_str.to_string());
                Ok(AddressState::PublicationSection { naddr })
            }
            None => Ok(AddressState::Note {
                note_id: id_str.to_string(),
                from_voice: None,
                event: None,
            }),
        },
        30045 => match event {
            Some(ev) => {
                let identifier = ev.tags.identifier().unwrap_or_default().to_string();
                let naddr = Coordinate::new(Kind::Custom(30045), ev.pubkey)
                    .identifier(identifier)
                    .to_bech32()
                    .unwrap_or_else(|_| id_str.to_string());
                Ok(AddressState::Directory { naddr })
            }
            None => Ok(AddressState::Note {
                note_id: id_str.to_string(),
                from_voice: None,
                event: None,
            }),
        },
        30817 => match event {
            Some(ev) => {
                let identifier = ev.tags.identifier().unwrap_or_default().to_string();
                let naddr = Coordinate::new(Kind::Custom(30817), ev.pubkey)
                    .identifier(identifier)
                    .to_bech32()
                    .unwrap_or_else(|_| id_str.to_string());
                Ok(AddressState::CustomNip { naddr })
            }
            None => Ok(AddressState::Note {
                note_id: id_str.to_string(),
                from_voice: None,
                event: None,
            }),
        },
        30818 => match event {
            Some(ev) => {
                let identifier = ev.tags.identifier().unwrap_or_default().to_string();
                let npub = ev.pubkey.to_bech32().unwrap_or_else(|_| ev.pubkey.to_hex());
                let naddr = Coordinate::new(Kind::Custom(30818), ev.pubkey)
                    .identifier(identifier.clone())
                    .to_bech32()
                    .ok();
                Ok(AddressState::Wiki {
                    npub,
                    identifier,
                    naddr,
                })
            }
            None => Ok(AddressState::Note {
                note_id: id_str.to_string(),
                from_voice: None,
                event: None,
            }),
        },
        // NKBIP-03 citations (regular kinds 30-33) are referenced via nevent,
        // so they arrive here rather than in `dispatch_naddr`.
        30..=33 => Ok(AddressState::Citation { naddr: id_str.to_string() }),
        // NIP-F4 podcast episode (regular kind 54) reached via nevent/note.
        #[cfg(feature = "podcasts")]
        54 => Ok(AddressState::PodcastEpisode {
            naddr: id_str.to_string(),
        }),
        31871 | 31872 | 31873 | 31874 | 11871 | 30392..=30395 => {
            let naddr = event
                .as_ref()
                .and_then(|ev| ev.coordinate())
                .and_then(|c| c.to_bech32().ok())
                .unwrap_or_else(|| id_str.to_string());
            Ok(AddressState::Attestation { naddr })
        }
        // NIP-B0 web bookmark (addressable, referenced via nevent). Rebuild
        // the naddr from the event's coordinate so the viewer fetches by
        // address (replaceable-aware) instead of freezing this event
        // version. Without an in-hand event (kind-hinted nevent, DB miss),
        // fall back to NoteViewer — it fetches by id and the content still
        // renders.
        39701 => match event {
            Some(event) => {
                let identifier = event.tags.identifier().unwrap_or_default().to_string();
                let naddr = Coordinate::new(Kind::WebBookmark, event.pubkey)
                    .identifier(identifier)
                    .to_bech32()
                    .unwrap_or_else(|_| id_str.to_string());
                Ok(AddressState::WebBookmark { naddr })
            }
            None => Ok(AddressState::Note {
                note_id: id_str.to_string(),
                from_voice: None,
                event: None,
            }),
        },
        31922 | 31923 | 30313 => match event {
            Some(ev) => {
                let identifier = ev.tags.identifier().unwrap_or_default().to_string();
                let naddr = Coordinate::new(Kind::Custom(kind), ev.pubkey)
                    .identifier(identifier)
                    .to_bech32()
                    .unwrap_or_else(|_| id_str.to_string());
                Ok(AddressState::CalendarEvent { naddr, from: None })
            }
            None => Ok(AddressState::Note {
                note_id: id_str.to_string(),
                from_voice: None,
                event: None,
            }),
        },
        31924 => match event {
            Some(ev) => {
                let identifier = ev.tags.identifier().unwrap_or_default().to_string();
                let naddr = Coordinate::new(Kind::Custom(31924), ev.pubkey)
                    .identifier(identifier)
                    .to_bech32()
                    .unwrap_or_else(|_| id_str.to_string());
                Ok(AddressState::CalendarCollection { naddr })
            }
            None => Ok(AddressState::Note {
                note_id: id_str.to_string(),
                from_voice: None,
                event: None,
            }),
        },
        31926 => match event {
            Some(ev) => {
                let identifier = ev.tags.identifier().unwrap_or_default().to_string();
                let naddr = Coordinate::new(Kind::Custom(31926), ev.pubkey)
                    .identifier(identifier)
                    .to_bech32()
                    .unwrap_or_else(|_| id_str.to_string());
                Ok(AddressState::AvailabilityTemplate { naddr })
            }
            None => Ok(AddressState::Note {
                note_id: id_str.to_string(),
                from_voice: None,
                event: None,
            }),
        },
        31925 => {
            if let Some(ref ev) = event
                && let Ok(rsvp) = crate::utils::nip52::parse_calendar_rsvp(ev)
                && let Ok(target_coord) = Coordinate::parse(&rsvp.event_coordinate)
                && let Ok(target_naddr) = target_coord.to_bech32()
            {
                return Ok(AddressState::CalendarEvent {
                    naddr: target_naddr,
                    from: None,
                });
            }
            Ok(AddressState::Note {
                note_id: id_str.to_string(),
                from_voice: None,
                event: event.map(Box::new),
            })
        }
        #[cfg(feature = "nests")]
        30312 => match event {
            Some(ev) => {
                let identifier = ev.tags.identifier().unwrap_or_default().to_string();
                let naddr = Coordinate::new(Kind::Custom(30312), ev.pubkey)
                    .identifier(identifier)
                    .to_bech32()
                    .unwrap_or_else(|_| id_str.to_string());
                Ok(AddressState::Nest { naddr })
            }
            None => Ok(AddressState::Note {
                note_id: id_str.to_string(),
                from_voice: None,
                event: None,
            }),
        },
        34550 => match event {
            Some(ev) => {
                let identifier = ev.tags.identifier().unwrap_or_default().to_string();
                let naddr = Coordinate::new(Kind::Custom(34550), ev.pubkey)
                    .identifier(identifier)
                    .to_bech32()
                    .unwrap_or_else(|_| id_str.to_string());
                Ok(AddressState::Community { naddr })
            }
            None => Ok(AddressState::Note {
                note_id: id_str.to_string(),
                from_voice: None,
                event: None,
            }),
        },
        _ => Ok(AddressState::Note {
            note_id: id_str.to_string(),
            from_voice: None,
            event: event.map(Box::new),
        }),
    }
}

#[component]
fn EntityRatingAddressView(naddr: String) -> Element {
    let mut record = use_signal(|| None::<nostrblue_protocol::ratings::EntityRatingRecord>);
    let mut loading = use_signal(|| true);
    let guard = use_stale_guard();

    use_effect(use_reactive(&naddr, move |addr| {
        let stamp = guard.bump();
        loading.set(true);
        spawn(async move {
            let fetched = if let Ok(parsed) = crate::utils::nips::nip19::parse_naddr(&addr) {
                crate::stores::nostr_client::fetch_event_by_coordinate_with_relays(
                    parsed.kind,
                    parsed.pubkey,
                    parsed.identifier,
                    parsed.relay_hints,
                )
                .await
                .ok()
                .flatten()
                .and_then(|ev| nostrblue_protocol::ratings::parse_entity_rating(&ev))
            } else {
                None
            };
            if !guard.is_stale(stamp) {
                record.set(fetched);
                loading.set(false);
            }
        });
    }));

    rsx! {
        div { class: "min-h-screen",
            ViewerHeader {
                back_to: None,
                title: "Entity Rating".to_string(),
            }
            div { class: "max-w-2xl mx-auto px-4 py-6 space-y-4",
                if *loading.read() {
                    div { class: "py-12 flex justify-center",
                        div { class: "w-10 h-10 rounded-full nb-orb-surface flex items-center justify-center text-primary",
                            SpinnerIcon { class: "w-5 h-5 animate-spin".to_string() }
                        }
                    }
                } else if let Some(ref rec) = *record.read() {
                    h1 { class: "text-lg font-bold", "Entity Rating ({rec.mark.as_str()})" }
                    crate::components::EntityRatingCard { rating: rec.clone() }
                    if let Ok(_) = nostr::nips::nip01::Coordinate::parse(&rec.target_key) {
                        crate::components::attestations::AttestationTargetPreview {
                            assertion_ref: nostrblue_protocol::attestations::AssertionRef::Address(rec.target_key.clone()),
                        }
                    } else if rec.target_key.len() == 64 && rec.target_key.chars().all(|c| c.is_ascii_hexdigit()) {
                        crate::components::attestations::AttestationTargetPreview {
                            assertion_ref: nostrblue_protocol::attestations::AssertionRef::EventId(rec.target_key.clone()),
                        }
                    }
                } else {
                    div { class: "py-12 text-center text-sm text-muted-foreground",
                        "Rating not found on connected relays."
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn long_form_event(identifier: &str, hashtags: &[&str]) -> nostr::event::Event {
        let keys = Keys::generate();
        let mut tags = vec![Tag::identifier(identifier)];
        for tag in hashtags {
            tags.push(Tag::hashtag(*tag));
        }
        EventBuilder::new(Kind::LongFormTextNote, "## Ingredients\n\n- flour\n\n## Directions\n\n1. Mix")
            .tags(tags)
            .finalize(&keys)
            .unwrap()
    }

    fn test_coord(identifier: &str) -> Nip19Coordinate {
        let keys = Keys::generate();
        Nip19Coordinate::new(
            Coordinate::new(Kind::LongFormTextNote, keys.public_key())
                .identifier(identifier.to_string()),
            vec![],
        )
    }

    #[test]
    fn dispatch_30023_with_cooking_tag_routes_to_recipe() {
        let event = long_form_event("grandmas-pie", &["nostrcooking", "nostrcooking-dessert"]);
        let state = dispatch_by_event_kind(30023, "nevent1placeholder", Some(event)).unwrap();
        assert!(matches!(state, AddressState::Recipe { .. }));
        if let AddressState::Recipe { naddr } = state {
            let parsed = crate::utils::nips::nip19::parse_naddr(&naddr).unwrap();
            assert_eq!(parsed.kind, 30023);
            assert_eq!(parsed.identifier, "grandmas-pie");
        }
    }

    #[test]
    fn dispatch_30023_with_zapcooking_tag_routes_to_recipe() {
        let event = long_form_event("soup", &["zapcooking"]);
        let state = dispatch_by_event_kind(30023, "nevent1placeholder", Some(event)).unwrap();
        assert!(matches!(state, AddressState::Recipe { .. }));
    }

    #[test]
    fn dispatch_30023_without_cooking_tag_routes_to_article() {
        let event = long_form_event("my-article", &["bitcoin"]);
        let state = dispatch_by_event_kind(30023, "nevent1placeholder", Some(event)).unwrap();
        assert!(matches!(state, AddressState::Article { .. }));
        if let AddressState::Article { naddr } = state {
            let parsed = crate::utils::nips::nip19::parse_naddr(&naddr).unwrap();
            assert_eq!(parsed.identifier, "my-article");
        }
    }

    #[tokio::test]
    async fn dispatch_naddr_recipe_identifier_fast_path() {
        let coord = test_coord("recipe:pasta");
        let state = dispatch_naddr(30023, "naddr1placeholder".to_string(), &coord, None)
            .await
            .unwrap();
        assert!(matches!(state, AddressState::Recipe { .. }));
    }

    #[tokio::test]
    async fn dispatch_naddr_cold_db_defers_to_long_form_resolver() {
        // get_client() reads a GlobalSignal, which requires a Dioxus runtime.
        // Enter an empty VirtualDom's runtime; NOSTR_CLIENT defaults to None
        // there, so the DB lookup misses and dispatch defers to the resolver.
        let vdom = dioxus::prelude::VirtualDom::new(|| rsx! { div {} });
        let _guard = dioxus::core::RuntimeGuard::new(vdom.runtime());
        let coord = test_coord("grandmas-pie");
        let state = dispatch_naddr(30023, "naddr1placeholder".to_string(), &coord, None)
            .await
            .unwrap();
        assert!(matches!(state, AddressState::LongForm { .. }));
    }

    fn webbookmark_event(identifier: &str) -> nostr::event::Event {
        let keys = Keys::generate();
        let tags = vec![Tag::identifier(identifier), Tag::custom("title", ["A title"])];
        EventBuilder::new(Kind::WebBookmark, "A description")
            .tags(tags)
            .finalize(&keys)
            .unwrap()
    }

    #[test]
    fn dispatch_39701_event_routes_to_webbookmark_viewer_with_rebuilt_naddr() {
        // A nevent reference to a kind 39701 bookmark (the nevent carries no
        // kind TLV, so dispatch happens on the fetched event) must land in
        // the WebBookmark viewer, addressed by the rebuilt coordinate naddr.
        let event = webbookmark_event("alice.blog/post");
        let state = dispatch_by_event_kind(39701, "nevent1placeholder", Some(event)).unwrap();
        match state {
            AddressState::WebBookmark { naddr } => {
                let parsed = crate::utils::nips::nip19::parse_naddr(&naddr).unwrap();
                assert_eq!(parsed.kind, 39701);
                assert_eq!(parsed.identifier, "alice.blog/post");
            }
            other => {
                let _ = other;
                panic!("expected AddressState::WebBookmark for kind 39701");
            }
        }
    }

    #[test]
    fn dispatch_39701_without_event_falls_back_to_note() {
        // Kind-hinted nevent with a DB miss: no coordinate available, so the
        // NoteViewer fetches by id (content still renders).
        let state = dispatch_by_event_kind(39701, "nevent1placeholder", None).unwrap();
        assert!(matches!(state, AddressState::Note { .. }));
    }

    #[tokio::test]
    async fn dispatch_naddr_39701_routes_to_webbookmark() {
        // naddr links to bookmarks dispatch instantly (no fetch needed at
        // dispatch time) — previously this errored with "Addressable event
        // kind 39701 (Content) is not yet supported."
        let coord = test_coord("alice.blog/post");
        let state = dispatch_naddr(39701, "naddr1placeholder".to_string(), &coord, None)
            .await
            .unwrap();
        assert!(matches!(state, AddressState::WebBookmark { .. }));
    }

    #[tokio::test]
    async fn dispatch_naddr_39000_routes_to_group_detail_with_invite() {
        let mut coord = test_coord("rust-builders");
        coord.relays = vec![RelayUrl::parse("wss://groups.example").unwrap()];
        let state = dispatch_naddr(
            39000,
            "naddr1placeholder".to_string(),
            &coord,
            Some("inv123".to_string()),
        )
        .await
        .unwrap();
        match state {
            AddressState::Redirect(route) => match *route {
                Route::GroupDetail {
                    group_id, invite, ..
                } => {
                    assert_eq!(group_id, "rust-builders");
                    assert_eq!(invite.as_deref(), Some("inv123"));
                }
                other => panic!("unexpected route: {other:?}"),
            },
            _ => panic!("expected Redirect to GroupDetail"),
        }
    }

    #[test]
    fn try_decode_profile_address_extracts_canonical_hex_and_hints() {
        let keys = Keys::generate();
        let pk = keys.public_key();
        let npub = pk.to_bech32().unwrap();
        let (hex_a, hints_a) = try_decode_profile_address(&npub).expect("npub decoded");
        assert_eq!(hex_a, pk.to_hex());
        assert!(hints_a.is_empty());

        let relay = RelayUrl::parse("wss://relay.example.com").unwrap();
        let nprofile = Nip19Profile::new(pk, vec![relay.clone()])
            .to_bech32()
            .unwrap();
        let (hex_b, hints_b) = try_decode_profile_address(&nprofile).expect("nprofile decoded");
        assert_eq!(hex_b, pk.to_hex());
        assert_eq!(hints_b, vec![relay.to_string()]);

        assert!(try_decode_profile_address("note1invalid").is_none());
    }

    #[test]
    fn private_key_addresses_are_redacted_from_loading_and_error_views() {
        let keys = Keys::generate();
        let nsec = keys.secret_key().to_bech32().unwrap();
        let npub = keys.public_key().to_bech32().unwrap();

        for secret in [
            nsec.as_str(),
            &nsec.to_ascii_uppercase(),
            &format!("nostr:{nsec}"),
            &format!("web+nostr:{nsec}?invite=abc"),
            "ncryptsec1qqqqqqqqqqqqqqqqqqqqqq",
            "nostr:ncryptsec1qqqqqqqqqqqqqqqqqqqqqq",
        ] {
            assert!(is_private_key_address(secret), "expected secret: {secret}");
            assert_eq!(
                displayable_address_for_status(secret),
                None,
                "private key must never be echoed in Loading/Error UI: {secret}"
            );
        }

        assert_eq!(displayable_address_for_status(&npub), Some(npub.as_str()));
        assert_eq!(
            displayable_address_for_status("naddr1example"),
            Some("naddr1example")
        );
    }
}
