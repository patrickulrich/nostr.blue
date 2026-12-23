//! Pin Board Detail Viewer (`kind 30067` + `kind 39067`) — NBIP-01 v1.1
//!
//! Implements all 10 spec-native NBIP-01 experiences:
//! 1. Unified `52px` frosted header (`ADDRESS_CUSTOM_HEADER_ACTIVE`)
//! 2. Curator `AuthorHeader` + `WotAuthorCue` + real profile `lud16`/`lud06` for `ZapModal`
//! 3. Fixed zap total display (`fetch_pinboard_zap_total` already returns sats)
//! 4. Collaborative contributor filter (`Everyone | WoT | Owner`)
//! 5. Section filter pills from pins' `t` tags (`day-1`, `food`, `mains`, `color`, etc.)
//! 6. Playable Mixtape "Play Board" CTA (queues audio/music pins or attached soundtrack into `music_player`)
//! 7. Frameless Moodboard mode + 5-swatch `derive_moodboard_palette` bar + full-screen Slideshow
//! 8. Curator Dice Roll ("Pick One" random pin drawer into `PinDetailModal`)
//! 9. 1-Tap Remix Board modal (`remix_pinboard`)
//! 10. Split-pane `PinDetailModal` (reverse `#d` discovery + pin comments) & live board `CommentThreadSection`
use super::CommentThreadSection;
use crate::components::board::item_selector::PinToBoardModal;
use crate::components::board::trip_board_panel::TripBoardPanel;
use crate::components::icons::{
    ArrowLeftIcon, ChevronLeftAlt2Icon, ChevronRightAlt2Icon, CompassIcon, CopyIcon, EditSquareIcon,
    GridIcon, ImageAltIcon, PinIcon, PlaySolidIcon, PlusIcon, ShareNodesAltIcon, ShuffleIcon,
    SparklesIcon, TrashBinIcon, UsersIcon, XIcon, ZapOutlineIcon,
};
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::{
    AuthorHeader, ConfirmModal, HashtagBadge, Modal, PinCardMosaicSkeleton, PinDetailModal,
    PinMosaicGrid, PinToBoardRequest, ShareModal, ShareTarget, WotAuthorCue, ZapModal,
};
use crate::hooks::{use_author_metadata, use_comment_thread_for_coordinate, use_stale_guard};
use crate::routes::Route;
use crate::stores::auth_store;
use crate::stores::music_player::{self, MusicTrack};
use crate::stores::nostr_client::{self, HAS_SIGNER};
use crate::stores::nostr_music;
use crate::stores::pin_boards_store::{
    self, delete_pinboard, derive_moodboard_palette, enrich_pins_metadata,
    fetch_pinboard_reaction_count, fetch_pinboard_zap_total, fetch_pins_for_board_filtered,
    has_user_reacted_to_pinboard, preset_for, remix_pinboard, section_label_for_tag,
    toggle_pinboard_reaction, BoardDomainId, Pin, PinMetadata, PinReference, Pinboard,
};
use crate::stores::social::wot_store;
use crate::utils::format::format_npub_short;
use crate::utils::validation::is_valid_http_url;
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use nostr::event::EventId;
use nostr::nips::nip01::Coordinate;
use std::collections::HashMap;
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum ContributorScope {
    #[default]
    Everyone,
    Wot,
    Owner,
}

#[component]
pub fn PinboardViewer(naddr: String) -> Element {
    let naddr_for_edit = naddr.clone();
    let toast = consume_toast();
    let nav = navigator();

    let mut board = use_signal(|| None::<Pinboard>);
    let mut pins = use_signal(Vec::<Pin>::new);
    let mut loading = use_signal(|| true);
    let mut pins_loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let mut pin_metadata = use_signal(HashMap::<String, PinMetadata>::new);

    let mut reaction_count = use_signal(|| 0usize);
    let mut zap_total_sats = use_signal(|| 0u64);
    let mut has_reacted = use_signal(|| false);
    let mut reaction_loading = use_signal(|| false);

    let mut contributor_scope = use_signal(|| ContributorScope::Everyone);
    let mut active_section = use_signal(|| None::<String>);
    let mut moodboard_mode = use_signal(|| false);
    let mut trip_mode = use_signal(|| false);
    let mut slideshow_index = use_signal(|| None::<usize>);
    let mut playing_board = use_signal(|| false);

    let mut show_zap_modal = use_signal(|| false);
    let mut show_share_modal = use_signal(|| false);
    let mut show_delete_confirm = use_signal(|| false);
    let mut deleting = use_signal(|| false);
    let mut show_remix_modal = use_signal(|| false);
    let mut remix_title = use_signal(String::new);
    let mut remix_desc = use_signal(String::new);
    let mut remixing = use_signal(|| false);
    let mut pin_to_board_request: Signal<Option<PinToBoardRequest>> = use_signal(|| None);
    let mut inspected_pin: Signal<Option<(Pin, Option<PinMetadata>)>> = use_signal(|| None);

    let board_guard = use_stale_guard();
    let detail_guard = use_stale_guard();

    let is_owner = use_memo(move || {
        if let Some(ref b) = *board.read()
            && let Some(pubkey) = auth_store::get_pubkey()
        {
            return b.pubkey == pubkey;
        }
        false
    });

    // Fetch board metadata
    use_effect(use_reactive(&naddr, move |naddr_clone| {
        if !*nostr_client::CLIENT_INITIALIZED.read() {
            return;
        }
        let stamp = board_guard.bump();
        detail_guard.bump();
        board.set(None);
        pins.set(Vec::new());
        pin_metadata.set(HashMap::new());
        reaction_count.set(0);
        zap_total_sats.set(0);
        has_reacted.set(false);
        active_section.set(None);
        contributor_scope.set(ContributorScope::Everyone);
        loading.set(true);
        pins_loading.set(true);
        error.set(None);
        spawn(async move {
            let res = pin_boards_store::fetch_pinboard_by_naddr(&naddr_clone).await;
            if board_guard.is_stale(stamp) {
                return;
            }
            match res {
                Ok(Some(b)) => {
                    let dom = b.domain_id();
                    moodboard_mode.set(dom == BoardDomainId::Moodboard);
                    trip_mode.set(dom == BoardDomainId::TripBoard);
                    board.set(Some(b));
                    loading.set(false);
                }
                Ok(None) => {
                    error.set(Some("Board not found".to_string()));
                    loading.set(false);
                }
                Err(e) => {
                    error.set(Some(e));
                    loading.set(false);
                }
            }
        });
    }));

    // Fetch pins + engagement once board resolves
    use_effect(move || {
        let board_ref = board.read();
        if let Some(ref b) = *board_ref {
            let a_tag = b.a_tag.clone();
            let a_tag_for_engagement = a_tag.clone();
            let owner_pubkey = b.pubkey.clone();
            let is_collaborative = b.collaborative;
            let stamp = detail_guard.bump();
            pins_loading.set(true);
            spawn(async move {
                let result = if is_collaborative {
                    fetch_pins_for_board_filtered(&a_tag, None, None).await
                } else {
                    fetch_pins_for_board_filtered(&a_tag, Some(&owner_pubkey), None).await
                };
                if detail_guard.is_stale(stamp) {
                    return;
                }
                match result {
                    Ok(fetched_pins) => {
                        let metadata = enrich_pins_metadata(&fetched_pins).await;
                        if detail_guard.is_stale(stamp) {
                            return;
                        }
                        pin_metadata.set(metadata);
                        pins.set(fetched_pins);
                    }
                    Err(e) => log::error!("Failed to fetch pins: {}", e),
                }
                pins_loading.set(false);
            });
            spawn(async move {
                let has_signer = *HAS_SIGNER.peek();
                let reacted_fut = async {
                    if has_signer {
                        has_user_reacted_to_pinboard(&a_tag_for_engagement).await.ok()
                    } else {
                        None
                    }
                };
                let (count_res, total_res, reacted_opt) = futures::future::join3(
                    fetch_pinboard_reaction_count(&a_tag_for_engagement),
                    fetch_pinboard_zap_total(&a_tag_for_engagement),
                    reacted_fut,
                )
                .await;
                if detail_guard.is_stale(stamp) {
                    return;
                }
                if let Ok(count) = count_res {
                    reaction_count.set(count);
                }
                if let Ok(total_sats) = total_res {
                    zap_total_sats.set(total_sats);
                }
                if let Some(reacted) = reacted_opt {
                    has_reacted.set(reacted);
                }
            });
        }
    });

    // Curator profile metadata (powers AuthorHeader + real ZapModal lud16/lud06)
    let curator_pubkey = board
        .read()
        .as_ref()
        .map(|b| b.pubkey.clone())
        .unwrap_or_default();
    let curator_meta = use_author_metadata(curator_pubkey.clone());
    let curator_name = curator_meta
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| {
            if curator_pubkey.is_empty() {
                "Curator".to_string()
            } else {
                format_npub_short(&curator_pubkey)
            }
        });
    let curator_pic = curator_meta.read().as_ref().and_then(|m| m.picture.clone());
    let curator_lud16 = curator_meta.read().as_ref().and_then(|m| m.lud16.clone());
    let curator_lud06 = curator_meta.read().as_ref().and_then(|m| m.lud06.clone());

    // Live NIP-22 comment thread for this board coordinate
    let board_root_id = use_memo(move || {
        board
            .read()
            .as_ref()
            .and_then(|b| EventId::from_hex(&b.event_id).ok())
    });
    let board_coordinate = use_memo(move || {
        board
            .read()
            .as_ref()
            .and_then(|b| Coordinate::parse(&b.a_tag).ok())
    });
    let comment_thread = use_comment_thread_for_coordinate(board_root_id, board_coordinate);

    let handle_pin_deleted = use_callback(move |event_id: String| {
        pins.write().retain(|p| p.event_id != event_id);
        pin_metadata.write().remove(&event_id);
    });
    let handle_pin_to_board = use_callback(move |req: PinToBoardRequest| {
        pin_to_board_request.set(Some(req));
    });
    let handle_inspect_pin = use_callback(move |pair: (Pin, Option<PinMetadata>)| {
        inspected_pin.set(Some(pair));
    });

    let handle_delete = move |_| {
        let board_ref = board.read();
        if let Some(ref b) = *board_ref {
            let board_clone = b.clone();
            drop(board_ref);
            deleting.set(true);
            let nav = nav;
            spawn(async move {
                match delete_pinboard(&board_clone).await {
                    Ok(_) => {
                        nav.push(Route::PinBoardsHome {});
                    }
                    Err(e) => {
                        log::error!("Failed to delete board: {}", e);
                        deleting.set(false);
                        show_delete_confirm.set(false);
                    }
                }
            });
        }
    };

    let handle_toggle_reaction = move |_| {
        if !*HAS_SIGNER.read() {
            return;
        }
        let board_ref = board.read();
        if let Some(ref b) = *board_ref {
            let board_clone = b.clone();
            let currently_reacted = *has_reacted.peek();
            let current_count = *reaction_count.peek();
            drop(board_ref);
            has_reacted.set(!currently_reacted);
            if currently_reacted {
                reaction_count.set(current_count.saturating_sub(1));
            } else {
                reaction_count.set(current_count + 1);
            }
            reaction_loading.set(true);
            spawn(async move {
                if let Err(e) = toggle_pinboard_reaction(&board_clone, "+").await {
                    log::error!("Failed to toggle reaction: {}", e);
                    has_reacted.set(currently_reacted);
                    reaction_count.set(current_count);
                }
                reaction_loading.set(false);
            });
        }
    };

    // Derive section tabs + filtered pin list
    let _wot_ver = *wot_store::WOT_VERSION.read();
    let owner_pk = board
        .read()
        .as_ref()
        .map(|b| b.pubkey.clone())
        .unwrap_or_default();
    let is_collab = board.read().as_ref().is_some_and(|b| b.collaborative);
    let cur_scope = *contributor_scope.read();
    let cur_section = active_section.read().clone();

    let all_section_tags: Vec<(String, String)> = {
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for pin in pins.read().iter() {
            for tag in &pin.tags {
                let norm = tag.trim().to_ascii_lowercase();
                if let Some(label) = section_label_for_tag(&norm)
                    && seen.insert(norm.clone())
                {
                    out.push((norm, label));
                }
            }
        }
        out
    };

    let filtered_pins: Vec<Pin> = pins
        .read()
        .iter()
        .filter(|pin| {
            if is_collab {
                match cur_scope {
                    ContributorScope::Everyone => true,
                    ContributorScope::Owner => pin.pubkey == owner_pk,
                    ContributorScope::Wot => {
                        pin.pubkey == owner_pk || wot_store::is_known_or_trusted(&pin.pubkey)
                    }
                }
            } else {
                true
            }
        })
        .filter(|pin| match cur_section {
            None => true,
            Some(ref sec) => pin.tags.iter().any(|t| t.eq_ignore_ascii_case(sec)),
        })
        .cloned()
        .collect();

    let playable_count = filtered_pins.iter().filter(|p| p.is_playable()).count();
    let has_soundtrack = board
        .read()
        .as_ref()
        .is_some_and(|b| b.soundtrack_coordinate().is_some());
    let show_play_board = playable_count > 0 || has_soundtrack;

    // Collect visual image pins for Moodboard palette + slideshow
    let visual_pins: Vec<(Pin, String, String)> = {
        let meta = pin_metadata.read();
        filtered_pins
            .iter()
            .filter_map(|p| {
                let img = p
                    .image
                    .clone()
                    .filter(|u| is_valid_http_url(u))
                    .or_else(|| {
                        meta.get(&p.event_id)
                            .and_then(|m| m.image.clone())
                            .filter(|u| is_valid_http_url(u))
                    })
                    .or_else(|| {
                        let raw = p.reference.display_ref();
                        if matches!(p.content_type(), pin_boards_store::PinContentType::Image)
                            && is_valid_http_url(&raw)
                        {
                            Some(raw)
                        } else {
                            None
                        }
                    })?;
                let title = meta
                    .get(&p.event_id)
                    .and_then(|m| m.title.clone())
                    .or_else(|| p.title.clone())
                    .unwrap_or_else(|| p.display_title());
                Some((p.clone(), img, title))
            })
            .collect()
    };

    let palette_swatches = {
        let seeds: Vec<String> = board
            .read()
            .as_ref()
            .map(|b| {
                let mut v = vec![b.a_tag.clone(), b.title.clone()];
                for (_, img, _) in visual_pins.iter().take(8) {
                    v.push(img.clone());
                }
                v
            })
            .unwrap_or_default();
        derive_moodboard_palette(&seeds)
    };

    // Playable Mixtape Board handler: resolve audio tracks or attached soundtrack into `music_player`
    let handle_play_board = {
        let pins_snapshot = filtered_pins.clone();
        let board_opt = board.read().clone();
        let toast_api = toast;
        move |_| {
            if *playing_board.read() {
                return;
            }
            playing_board.set(true);
            let pins_vec = pins_snapshot.clone();
            let soundtrack_coord = board_opt
                .as_ref()
                .and_then(|b| b.soundtrack_coordinate().map(str::to_string));
            spawn(async move {
                let mut tracks: Vec<MusicTrack> = Vec::new();
                // 1. Check attached board soundtrack (`31237:` radio or `34139:` playlist)
                if let Some(ref coord_str) = soundtrack_coord
                    && let Ok(coord) = Coordinate::parse(coord_str)
                {
                    if coord.kind.as_u16() == 31237 {
                        if let Ok(Some(ev)) = nostr_client::fetch_event_by_coordinate_with_relays(
                            coord.kind.as_u16(),
                            coord.public_key.to_hex(),
                            coord.identifier.clone(),
                            vec![],
                        )
                        .await
                            && let Ok(station) = crate::utils::radio::RadioStation::from_event(&ev)
                        {
                            music_player::play_radio_station(&station, None);
                            playing_board.set(false);
                            return;
                        }
                    } else if coord.kind.as_u16() == 34139
                        && let Ok(Some(pl)) =
                            nostr_music::fetch_playlist_by_coordinate_with_kind(
                                coord.kind.as_u16(),
                                &coord.public_key.to_hex(),
                                &coord.identifier,
                                vec![],
                            )
                            .await
                    {
                        for t_ref in pl.track_refs.iter().take(25) {
                            if let Ok(tc) = Coordinate::parse(t_ref)
                                && let Ok(Some(ev)) =
                                    nostr_client::fetch_event_by_coordinate_with_relays(
                                        tc.kind.as_u16(),
                                        tc.public_key.to_hex(),
                                        tc.identifier,
                                        vec![],
                                    )
                                    .await
                                && let Ok(nt) = nostr_music::parse_track_event(&ev)
                            {
                                tracks.push(MusicTrack::from(nt));
                            }
                        }
                    }
                }
                // 2. Collect playable pinned tracks (`36787` / `32123` / `31337` / `31237`)
                for pin in pins_vec.iter().filter(|p| p.is_playable()).take(25) {
                    if let PinReference::Coordinate { address, .. } = &pin.reference
                        && let Ok(coord) = Coordinate::parse(address)
                        && let Ok(Some(ev)) = nostr_client::fetch_event_by_coordinate_with_relays(
                            coord.kind.as_u16(),
                            coord.public_key.to_hex(),
                            coord.identifier.clone(),
                            vec![],
                        )
                        .await
                    {
                        if coord.kind.as_u16() == 31237
                            && tracks.is_empty()
                            && let Ok(station) = crate::utils::radio::RadioStation::from_event(&ev)
                        {
                            music_player::play_radio_station(&station, None);
                            playing_board.set(false);
                            return;
                        }
                        if let Ok(nt) = nostr_music::parse_track_event(&ev) {
                            tracks.push(MusicTrack::from(nt));
                        }
                    }
                }
                if let Some(first) = tracks.first().cloned() {
                    let count = tracks.len();
                    music_player::play_track(first, Some(tracks), Some(0));
                    toast_api.success(
                        "Playing board".to_string(),
                        ToastOptions::new()
                            .description(format!("Queued {count} track(s) in player"))
                            .duration(Duration::from_secs(2))
                            .permanent(false),
                    );
                } else {
                    toast_api.info(
                        "No playable audio found".to_string(),
                        ToastOptions::new()
                            .description("Could not load audio tracks for this board.")
                            .duration(Duration::from_secs(2))
                            .permanent(false),
                    );
                }
                playing_board.set(false);
            });
        }
    };

    // Curator Dice Roll ("Pick One")
    let handle_dice_roll = {
        let pool = filtered_pins.clone();
        let meta_map = pin_metadata.read().clone();
        move |_| {
            if pool.is_empty() {
                return;
            }
            let idx = (crate::platform::timestamp::now_millis() as usize) % pool.len();
            if let Some(chosen) = pool.get(idx).cloned() {
                let meta = meta_map.get(&chosen.event_id).cloned();
                inspected_pin.set(Some((chosen, meta)));
            }
        }
    };

    // 1-Tap Remix submit
    let pins_for_remix = filtered_pins.clone();
    let handle_confirm_remix = move |_| {
        let Some(source_board) = board.read().clone() else {
            return;
        };
        let title_str = remix_title.read().trim().to_string();
        if title_str.is_empty() || *remixing.read() {
            return;
        }
        let desc_str = remix_desc.read().trim().to_string();
        let pins_to_copy = pins_for_remix.clone();
        let nav_inner = nav;
        let toast_api = toast;
        remixing.set(true);
        spawn(async move {
            let desc_opt = if desc_str.is_empty() {
                None
            } else {
                Some(desc_str)
            };
            match remix_pinboard(&source_board, &pins_to_copy, title_str, desc_opt).await {
                Ok(new_naddr) => {
                    toast_api.success(
                        "Board remixed!".to_string(),
                        ToastOptions::new()
                            .description("Your copy has been published.")
                            .duration(Duration::from_secs(2))
                            .permanent(false),
                    );
                    show_remix_modal.set(false);
                    remixing.set(false);
                    nav_inner.push(Route::PinBoardDetail { naddr: new_naddr });
                }
                Err(e) => {
                    toast_api.error(
                        "Remix failed".to_string(),
                        ToastOptions::new()
                            .description(e)
                            .duration(Duration::from_secs(3))
                            .permanent(false),
                    );
                    remixing.set(false);
                }
            }
        });
    };

    let pin_count = filtered_pins.len();
    let total_pin_count = pins.read().len();
    let current_board_a_tag = board.read().as_ref().map(|b| b.a_tag.clone());
    let board_domain = board
        .read()
        .as_ref()
        .map(|b| b.domain_id())
        .unwrap_or(BoardDomainId::General);
    let domain_preset = preset_for(board_domain);
    let geo_pin_count = filtered_pins.iter().filter(|p| p.geo.is_some()).count();
    let supports_trip_mode = board_domain == BoardDomainId::TripBoard || geo_pin_count >= 1;
    let is_trip_view = *trip_mode.read() && supports_trip_mode;
    let is_moodboard_view = *moodboard_mode.read() && !is_trip_view;

    rsx! {
        div { class: "min-h-screen",
            // Unified 52px frosted sticky header
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top",
                div { class: "max-w-[1600px] mx-auto h-[52px] px-3 sm:px-5 flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2 min-w-0",
                        Link {
                            to: Route::PinBoardsHome {},
                            class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition shrink-0",
                            title: "Back to Pinboards",
                            ArrowLeftIcon { class: "w-4 h-4".to_string() }
                        }
                        div { class: "min-w-0",
                            span { class: "text-sm sm:text-base font-bold text-foreground truncate block",
                                if let Some(ref b) = *board.read() {
                                    "{b.display_title()}"
                                } else {
                                    "Pinboard"
                                }
                            }
                        }
                    }

                    if let Some(ref b) = *board.read() {
                        div { class: "flex items-center gap-1 shrink-0",
                            // Dice Roll ("Pick One")
                            if !filtered_pins.is_empty() {
                                button {
                                    r#type: "button",
                                    class: "p-2 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                                    title: "Pick a random pin",
                                    onclick: handle_dice_roll,
                                    ShuffleIcon { class: "w-4 h-4".to_string() }
                                }
                            }
                            // Trip Map + Itinerary mode toggle
                            if supports_trip_mode {
                                button {
                                    r#type: "button",
                                    class: if is_trip_view {
                                        "p-2 rounded-full bg-primary/15 text-primary transition cursor-pointer"
                                    } else {
                                        "p-2 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer"
                                    },
                                    title: if is_trip_view { "Switch to Masonry Grid" } else { "Trip Itinerary & Map View" },
                                    onclick: move |_| {
                                        let next = !*trip_mode.peek();
                                        trip_mode.set(next);
                                        if next {
                                            moodboard_mode.set(false);
                                        }
                                    },
                                    if is_trip_view {
                                        GridIcon { class: "w-4 h-4".to_string() }
                                    } else {
                                        CompassIcon { class: "w-4 h-4".to_string() }
                                    }
                                }
                            }
                            // Moodboard frameless toggle
                            if !visual_pins.is_empty() {
                                button {
                                    r#type: "button",
                                    class: if is_moodboard_view {
                                        "p-2 rounded-full bg-primary/15 text-primary transition cursor-pointer"
                                    } else {
                                        "p-2 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer"
                                    },
                                    title: if is_moodboard_view { "Switch to Standard Grid" } else { "Frameless Moodboard View" },
                                    onclick: move |_| {
                                        let next = !*moodboard_mode.peek();
                                        moodboard_mode.set(next);
                                        if next {
                                            trip_mode.set(false);
                                        }
                                    },
                                    if is_moodboard_view {
                                        GridIcon { class: "w-4 h-4".to_string() }
                                    } else {
                                        ImageAltIcon { class: "w-4 h-4".to_string() }
                                    }
                                }
                            }
                            button {
                                r#type: "button",
                                class: "p-2 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                                onclick: move |_| show_share_modal.set(true),
                                title: "Share board",
                                ShareNodesAltIcon { class: "w-4 h-4".to_string() }
                            }
                            if *HAS_SIGNER.read() {
                                // 1-tap Remix Board
                                button {
                                    r#type: "button",
                                    class: "p-2 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                                    title: "Remix board",
                                    onclick: {
                                        let default_title = format!("{} (Remix)", b.display_title());
                                        let default_desc = b.description.clone().unwrap_or_default();
                                        move |_| {
                                            remix_title.set(default_title.clone());
                                            remix_desc.set(default_desc.clone());
                                            show_remix_modal.set(true);
                                        }
                                    },
                                    CopyIcon { class: "w-4 h-4".to_string() }
                                }
                                // Like
                                {
                                    let is_reacted = *has_reacted.read();
                                    let is_loading = *reaction_loading.read();
                                    let heart_class = if is_reacted {
                                        "p-2 rounded-full hover:bg-accent transition text-red-500 cursor-pointer"
                                    } else {
                                        "p-2 rounded-full hover:bg-accent transition text-muted-foreground hover:text-red-500 cursor-pointer"
                                    };
                                    rsx! {
                                        button {
                                            r#type: "button",
                                            class: "{heart_class}",
                                            disabled: is_loading,
                                            onclick: handle_toggle_reaction,
                                            title: if is_reacted { "Unlike" } else { "Like" },
                                            svg {
                                                "aria-hidden": "true",
                                                class: "w-4 h-4",
                                                fill: if is_reacted { "currentColor" } else { "none" },
                                                stroke: "currentColor",
                                                stroke_width: "2",
                                                view_box: "0 0 24 24",
                                                path {
                                                    stroke_linecap: "round",
                                                    stroke_linejoin: "round",
                                                    d: "M4.318 6.318a4.5 4.5 0 000 6.364L12 20.364l7.682-7.682a4.5 4.5 0 00-6.364-6.364L12 7.636l-1.318-1.318a4.5 4.5 0 00-6.364 0z",
                                                }
                                            }
                                        }
                                    }
                                }
                                // Zap curator
                                button {
                                    r#type: "button",
                                    class: "p-2 rounded-full hover:bg-accent transition text-amber-500 cursor-pointer",
                                    onclick: move |_| show_zap_modal.set(true),
                                    title: "Zap curator",
                                    ZapOutlineIcon { class: "w-4 h-4".to_string() }
                                }
                            }
                            if *is_owner.read() {
                                Link {
                                    to: Route::PinBoardEdit {
                                        naddr: naddr_for_edit.clone(),
                                    },
                                    class: "p-2 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition",
                                    title: "Edit board",
                                    EditSquareIcon { class: "w-4 h-4".to_string() }
                                }
                                button {
                                    r#type: "button",
                                    class: "p-2 rounded-full hover:bg-red-500/10 text-red-500 transition cursor-pointer",
                                    title: "Delete board",
                                    onclick: move |_| show_delete_confirm.set(true),
                                    TrashBinIcon { class: "w-4 h-4".to_string() }
                                }
                            }
                        }
                    }
                }
            }

            div { class: "max-w-[1600px] mx-auto px-3 sm:px-5 py-5 space-y-6",
                if *loading.read() {
                    BoardDetailSkeleton {}
                } else if let Some(ref err) = *error.read() {
                    div { class: "text-center py-14 space-y-3",
                        p { class: "text-destructive text-sm font-medium", "{err}" }
                        Link {
                            to: Route::PinBoardsHome {},
                            class: "text-primary text-sm hover:underline",
                            "Back to Pinboards"
                        }
                    }
                } else if let Some(ref b) = *board.read() {
                    // Hero & metadata
                    div { class: "space-y-4",
                        if let Some(ref img_url) = b.image {
                            div { class: "relative w-full h-44 sm:h-60 rounded-2xl overflow-hidden border border-border/60",
                                img {
                                    src: "{img_url}",
                                    alt: "{b.display_title()}",
                                    class: "w-full h-full object-cover",
                                }
                                div { class: "absolute inset-0 bg-gradient-to-t from-black/55 via-transparent to-transparent" }
                            }
                        }

                        div { class: "flex flex-col sm:flex-row sm:items-start justify-between gap-4",
                            div { class: "space-y-2.5 min-w-0 flex-1",
                                div { class: "flex flex-wrap items-center gap-2",
                                    if board_domain != BoardDomainId::General {
                                        span { class: "px-2.5 py-0.5 text-xs font-semibold rounded-full bg-primary/10 text-primary",
                                            "{domain_preset.display_name}"
                                        }
                                    }
                                    if b.collaborative {
                                        span { class: "inline-flex items-center gap-1 px-2.5 py-0.5 text-xs font-semibold rounded-full bg-blue-500/10 text-blue-600 dark:text-blue-400",
                                            UsersIcon { class: "w-3 h-3".to_string() }
                                            "Collaborative"
                                        }
                                    }
                                    for tag in b.tags.iter().take(4) {
                                        HashtagBadge { key: "{tag}", tag: tag.clone() }
                                    }
                                }

                                h1 { class: "text-2xl sm:text-3xl font-bold tracking-tight text-foreground",
                                    "{b.display_title()}"
                                }

                                if let Some(ref desc) = b.description {
                                    p { class: "text-sm text-muted-foreground max-w-2xl leading-relaxed",
                                        "{desc}"
                                    }
                                }

                                // Curator row + stats
                                div { class: "flex flex-wrap items-center gap-4 pt-1",
                                    AuthorHeader {
                                        pubkey: b.pubkey.clone(),
                                        name: curator_name.clone(),
                                        picture: curator_pic.clone(),
                                        avatar_class: "w-7 h-7 rounded-full".to_string(),
                                        badge: Some(rsx! { WotAuthorCue { author_pubkey: b.pubkey.clone() } }),
                                    }
                                    span { class: "text-xs text-muted-foreground",
                                        if *pins_loading.read() {
                                            "Loading pins..."
                                        } else if pin_count == total_pin_count {
                                            {format!("{pin_count} pin{}", if pin_count == 1 { "" } else { "s" })}
                                        } else {
                                            {format!("{pin_count} of {total_pin_count} pins")}
                                        }
                                    }
                                    {
                                        let reactions = *reaction_count.read();
                                        let zap_sats = *zap_total_sats.read();
                                        let zap_str = if zap_sats >= 1_000_000 {
                                            format!("{:.1}M sats", zap_sats as f64 / 1_000_000.0)
                                        } else if zap_sats >= 1_000 {
                                            format!("{:.1}k sats", zap_sats as f64 / 1_000.0)
                                        } else {
                                            format!("{zap_sats} sats")
                                        };
                                        rsx! {
                                            if reactions > 0 {
                                                span { class: "text-xs text-muted-foreground inline-flex items-center gap-1",
                                                    svg {
                                                        "aria-hidden": "true",
                                                        class: "w-3.5 h-3.5 text-red-500",
                                                        fill: "currentColor",
                                                        view_box: "0 0 24 24",
                                                        path { d: "M4.318 6.318a4.5 4.5 0 000 6.364L12 20.364l7.682-7.682a4.5 4.5 0 00-6.364-6.364L12 7.636l-1.318-1.318a4.5 4.5 0 00-6.364 0z" }
                                                    }
                                                    "{reactions}"
                                                }
                                            }
                                            if zap_sats > 0 {
                                                span { class: "text-xs text-muted-foreground inline-flex items-center gap-1",
                                                    ZapOutlineIcon { class: "w-3.5 h-3.5 text-amber-500".to_string() }
                                                    "{zap_str}"
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            // Primary domain action cluster (Play Board / Slideshow / Scoped + Add Pin)
                            div { class: "flex flex-wrap items-center gap-2 shrink-0",
                                if show_play_board {
                                    button {
                                        r#type: "button",
                                        disabled: *playing_board.read(),
                                        class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-full text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-60 transition cursor-pointer",
                                        onclick: handle_play_board,
                                        PlaySolidIcon { class: "w-3.5 h-3.5".to_string() }
                                        if *playing_board.read() { "Loading audio..." } else { "Play Board" }
                                    }
                                }
                                if is_moodboard_view && !visual_pins.is_empty() {
                                    button {
                                        r#type: "button",
                                        class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-full text-xs font-semibold border border-border bg-background hover:bg-accent transition cursor-pointer",
                                        onclick: move |_| slideshow_index.set(Some(0)),
                                        SparklesIcon { class: "w-3.5 h-3.5 text-primary".to_string() }
                                        "Slideshow"
                                    }
                                }
                                if *HAS_SIGNER.read() && (*is_owner.read() || b.collaborative) {
                                    Link {
                                        to: Route::PinNew {},
                                        class: "inline-flex items-center gap-1 px-3.5 py-2 rounded-full text-xs font-semibold border border-border bg-background hover:bg-accent transition",
                                        PlusIcon { class: "w-3.5 h-3.5".to_string() }
                                        "Add Pin"
                                    }
                                }
                            }
                        }

                        // Moodboard 5-swatch derived palette bar
                        if is_moodboard_view {
                            div { class: "flex items-center gap-2 pt-1",
                                span { class: "text-[11px] font-semibold uppercase tracking-wide text-muted-foreground",
                                    "Board Palette"
                                }
                                div { class: "flex items-center gap-1.5",
                                    for swatch in palette_swatches.iter() {
                                        div {
                                            key: "{swatch}",
                                            class: "w-6 h-6 rounded-full border border-border/70 shadow-xs",
                                            style: "background-color: {swatch};",
                                            title: "{swatch}",
                                        }
                                    }
                                }
                            }
                        }

                        // Collaborative contributor filter + Section tag filter rail
                        if is_collab || !all_section_tags.is_empty() {
                            div { class: "flex flex-wrap items-center justify-between gap-3 pt-2 border-t border-border/60",
                                if is_collab {
                                    div { class: "inline-flex items-center rounded-full bg-muted/70 p-0.5 text-xs",
                                        for (scope, label) in [
                                            (ContributorScope::Everyone, "Everyone"),
                                            (ContributorScope::Wot, "WoT"),
                                            (ContributorScope::Owner, "Owner"),
                                        ] {
                                            {
                                                let active = cur_scope == scope;
                                                rsx! {
                                                    button {
                                                        key: "{label}",
                                                        r#type: "button",
                                                        class: if active {
                                                            "px-3 py-1 rounded-full bg-background text-foreground font-semibold shadow-xs cursor-pointer"
                                                        } else {
                                                            "px-3 py-1 rounded-full text-muted-foreground hover:text-foreground cursor-pointer"
                                                        },
                                                        onclick: move |_| contributor_scope.set(scope),
                                                        "{label}"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }

                                if !all_section_tags.is_empty() {
                                    div { class: "flex items-center gap-1.5 overflow-x-auto scrollbar-none",
                                        button {
                                            r#type: "button",
                                            class: if cur_section.is_none() {
                                                "px-2.5 py-1 text-xs font-semibold rounded-full bg-primary text-primary-foreground whitespace-nowrap cursor-pointer"
                                            } else {
                                                "px-2.5 py-1 text-xs font-medium rounded-full bg-muted text-muted-foreground hover:text-foreground whitespace-nowrap cursor-pointer"
                                            },
                                            onclick: move |_| active_section.set(None),
                                            "All Sections"
                                        }
                                        for (norm_tag, label) in all_section_tags.iter() {
                                            {
                                                let norm_clone = norm_tag.clone();
                                                let is_sel = cur_section.as_deref() == Some(norm_tag.as_str());
                                                rsx! {
                                                    button {
                                                        key: "{norm_tag}",
                                                        r#type: "button",
                                                        class: if is_sel {
                                                            "px-2.5 py-1 text-xs font-semibold rounded-full bg-primary text-primary-foreground whitespace-nowrap cursor-pointer"
                                                        } else {
                                                            "px-2.5 py-1 text-xs font-medium rounded-full bg-muted text-muted-foreground hover:text-foreground whitespace-nowrap cursor-pointer"
                                                        },
                                                        onclick: move |_| active_section.set(Some(norm_clone.clone())),
                                                        "{label}"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Trip Itinerary & Map Mode (NBIP-01 TripBoard)
                    if is_trip_view {
                        TripBoardPanel {
                            board: b.clone(),
                            pins: filtered_pins.clone(),
                            metadata_map: pin_metadata.read().clone(),
                            on_inspect_pin: handle_inspect_pin,
                        }
                    }

                    // Pins masonry grid
                    if *pins_loading.read() {
                        PinMosaicGrid { pins: vec![], loading: true, skeleton_count: 8, has_more: false }
                    } else if filtered_pins.is_empty() {
                        div { class: "text-center py-14 text-muted-foreground space-y-2 border border-dashed border-border rounded-2xl",
                            PinIcon { class: "w-10 h-10 mx-auto opacity-30".to_string(), filled: false }
                            p { class: "text-sm font-medium text-foreground",
                                if total_pin_count == 0 {
                                    "This board has no pins yet."
                                } else {
                                    "No pins match the current filter."
                                }
                            }
                            if total_pin_count == 0 && (*is_owner.read() || b.collaborative) {
                                p { class: "text-xs",
                                    "Pin recipes, places, notes, photos, music, or nested boards from anywhere on the site."
                                }
                            }
                        }
                    } else {
                        PinMosaicGrid {
                            pins: filtered_pins.clone(),
                            is_owner: *is_owner.read(),
                            current_board_a_tag: current_board_a_tag.clone(),
                            on_delete: handle_pin_deleted,
                            metadata_map: pin_metadata.read().clone(),
                            frameless: is_moodboard_view,
                            has_more: false,
                            on_pin_to_board: handle_pin_to_board,
                            on_inspect_pin: handle_inspect_pin,
                        }
                    }

                    // Live NIP-22 board discussion
                    div { class: "pt-6 border-t border-border/70",
                        CommentThreadSection {
                            thread: comment_thread,
                            root: b.event.clone(),
                        }
                    }
                }
            }
        }

        // Full-screen Moodboard Slideshow Modal
        if let Some(idx) = *slideshow_index.read()
            && let Some((slide_pin, slide_img, slide_title)) = visual_pins.get(idx)
        {
            Modal {
                open: use_signal(|| true),
                size: ModalSize::Lg,
                class: "bg-black/95 text-white p-4 mx-2 max-h-[92vh] overflow-hidden flex flex-col".to_string(),
                on_close: Some(EventHandler::new(move |_| slideshow_index.set(None))),
                div { class: "flex items-center justify-between gap-2 pb-3",
                    span { class: "text-xs text-white/70 font-medium",
                        {format!("{} / {} · {}", idx + 1, visual_pins.len(), slide_title)}
                    }
                    button {
                        r#type: "button",
                        class: "p-1.5 rounded-full hover:bg-white/10 text-white cursor-pointer",
                        onclick: move |_| slideshow_index.set(None),
                        XIcon { class: "w-4 h-4".to_string() }
                    }
                }
                div { class: "relative flex-1 flex items-center justify-center min-h-[300px] max-h-[72vh] overflow-hidden",
                    img {
                        src: "{slide_img}",
                        alt: "{slide_title}",
                        class: "max-w-full max-h-[70vh] object-contain rounded-lg",
                    }
                    if visual_pins.len() > 1 {
                        button {
                            r#type: "button",
                            class: "absolute left-2 p-2.5 rounded-full bg-black/60 hover:bg-black/80 text-white cursor-pointer",
                            onclick: {
                                let total = visual_pins.len();
                                move |_| slideshow_index.set(Some((idx + total - 1) % total))
                            },
                            ChevronLeftAlt2Icon { class: "w-5 h-5".to_string() }
                        }
                        button {
                            r#type: "button",
                            class: "absolute right-2 p-2.5 rounded-full bg-black/60 hover:bg-black/80 text-white cursor-pointer",
                            onclick: {
                                let total = visual_pins.len();
                                move |_| slideshow_index.set(Some((idx + 1) % total))
                            },
                            ChevronRightAlt2Icon { class: "w-5 h-5".to_string() }
                        }
                    }
                }
                if !slide_pin.content.trim().is_empty() {
                    p { class: "pt-3 text-center text-sm text-white/85 italic",
                        "\"{slide_pin.content.trim()}\""
                    }
                }
            }
        }

        // 1-Tap Remix Board Modal
        if *show_remix_modal.read() {
            Modal {
                open: use_signal(|| true),
                size: ModalSize::Md,
                class: "bg-background p-5 mx-4".to_string(),
                on_close: Some(EventHandler::new(move |_| show_remix_modal.set(false))),
                div { class: "space-y-4",
                    div { class: "flex items-center justify-between",
                        DialogTitle { class: "text-lg font-bold flex items-center gap-2",
                            CopyIcon { class: "w-5 h-5 text-primary".to_string() }
                            "Remix Board"
                        }
                        button {
                            r#type: "button",
                            class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground",
                            onclick: move |_| show_remix_modal.set(false),
                            XIcon { class: "w-4 h-4".to_string() }
                        }
                    }
                    p { class: "text-xs text-muted-foreground",
                        {format!("Creates your own copy of this board and pins {} item(s) onto it.", filtered_pins.len())}
                    }
                    div { class: "space-y-3",
                        div {
                            label { class: "block text-xs font-semibold mb-1", "New Board Title" }
                            input {
                                class: "w-full px-3 py-2 text-sm border border-border rounded-lg bg-background focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                                r#type: "text",
                                value: "{remix_title}",
                                oninput: move |evt| remix_title.set(evt.value()),
                            }
                        }
                        div {
                            label { class: "block text-xs font-semibold mb-1", "Description (optional)" }
                            textarea {
                                class: "w-full px-3 py-2 text-sm border border-border rounded-lg bg-background resize-none focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                                rows: "2",
                                value: "{remix_desc}",
                                oninput: move |evt| remix_desc.set(evt.value()),
                            }
                        }
                    }
                    div { class: "flex justify-end gap-2 pt-2",
                        button {
                            r#type: "button",
                            class: "px-3.5 py-1.5 text-sm text-muted-foreground hover:text-foreground cursor-pointer",
                            disabled: *remixing.read(),
                            onclick: move |_| show_remix_modal.set(false),
                            "Cancel"
                        }
                        button {
                            r#type: "button",
                            class: "px-4 py-1.5 text-sm font-semibold rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                            disabled: *remixing.read() || remix_title.read().trim().is_empty(),
                            onclick: handle_confirm_remix,
                            if *remixing.read() { "Remixing..." } else { "Create Remix" }
                        }
                    }
                }
            }
        }

        if *show_share_modal.read()
            && let Some(ref b) = *board.read()
        {
            ShareModal {
                target: ShareTarget::event(&b.event.clone(), None),
                on_close: move |_| show_share_modal.set(false),
            }
        }
        if *show_zap_modal.read()
            && let Some(ref b) = *board.read()
        {
            ZapModal {
                recipient_pubkey: b.pubkey.clone(),
                recipient_name: curator_name.clone(),
                lud16: curator_lud16.clone(),
                lud06: curator_lud06.clone(),
                event_id: Some(b.event_id.clone()),
                on_close: move |_| show_zap_modal.set(false),
            }
        }
        if *show_delete_confirm.read() {
            ConfirmModal {
                title: "Delete Board".to_string(),
                message: "Are you sure you want to delete this board? This action cannot be undone. Existing pins will remain in your Pin Inbox."
                    .to_string(),
                confirm_text: Some("Delete".to_string()),
                cancel_text: Some("Cancel".to_string()),
                busy: *deleting.read(),
                on_confirm: handle_delete,
                on_cancel: move |_| show_delete_confirm.set(false),
            }
        }
        if let Some(ref req) = *pin_to_board_request.read() {
            PinToBoardModal {
                reference: req.reference.clone(),
                content_type: req.content_type.clone(),
                title: req.title.clone(),
                image: req.image.clone(),
                geo: req.geo,
                domain_preset: req.domain_preset,
                on_close: move |_| pin_to_board_request.set(None),
            }
        }
        if let Some((ref pin, ref meta)) = *inspected_pin.read() {
            PinDetailModal {
                pin: pin.clone(),
                metadata: meta.clone(),
                current_board_a_tag: current_board_a_tag.clone(),
                on_close: move |_| inspected_pin.set(None),
            }
        }
    }
}

/// Skeleton loader for board detail
#[component]
fn BoardDetailSkeleton() -> Element {
    rsx! {
        div { class: "animate-pulse space-y-4",
            div { class: "w-full h-48 sm:h-60 rounded-2xl bg-muted" }
            div { class: "h-8 w-64 bg-muted rounded" }
            div { class: "flex gap-2",
                div { class: "h-5 w-20 bg-muted rounded-full" }
                div { class: "h-5 w-16 bg-muted rounded-full" }
            }
            div { class: "space-y-2",
                div { class: "h-4 w-full max-w-xl bg-muted rounded" }
                div { class: "h-4 w-2/3 max-w-md bg-muted rounded" }
            }
            div { class: "columns-1 sm:columns-2 md:columns-3 lg:columns-4 xl:columns-5 gap-3 pt-2",
                for i in 0..8 {
                    PinCardMosaicSkeleton { key: "skeleton-{i}" }
                }
            }
        }
    }
}
