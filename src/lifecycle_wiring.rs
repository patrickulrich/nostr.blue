//! Wires root-crate and not-yet-extracted vertical lifecycle hooks into
//! `nostrblue_core::lifecycle` once at application startup.
//!
//! As each vertical crate is extracted in Phase 1A/1B, its hook registration
//! moves into that vertical crate's own `init()` function.

use std::sync::{Arc, Once};

use dioxus::prelude::*;
use nostrblue_core::lifecycle;
use nostrblue_core::stores::memory_trim::TrimLevel;

const EMOJI_CATALOG_ASSET: Asset = asset!("/assets/data/emoji-catalog.json");
const EMOJI_SUBDIVISIONS_ASSET: Asset = asset!("/assets/data/emoji-subdivisions.json");

static REGISTERED: Once = Once::new();

/// Idempotently register all root-level lifecycle hooks with `nostrblue-core`.
pub fn register_all() {
    REGISTERED.call_once(|| {
        lifecycle::register_pre_supersede_hook(pre_supersede);
        lifecycle::register_pre_clear_auth_hook(pre_clear_auth);
        lifecycle::register_logout_sync_hook(crate::stores::account_reset::reset_all_account_state);
        lifecycle::register_vault_lock_hook(
            crate::stores::account_reset::reset_in_memory_account_state,
        );
        lifecycle::register_post_logout_async_hook(post_logout_async);

        lifecycle::register_login_start_sync_hook(login_start_sync);
        lifecycle::register_login_settle_hook(login_settle);
        lifecycle::register_login_post_relays_hook(login_post_relays);
        lifecycle::register_login_post_lists_hook(login_post_lists);

        lifecycle::register_account_purge_sync_hook(account_purge_sync);
        lifecycle::register_account_purge_async_hook(account_purge_async);

        lifecycle::register_memory_trim_hook(memory_trim);
        lifecycle::register_proxy_change_hook(proxy_change);
        lifecycle::register_prefs_cache_snapshot_hook(
            crate::stores::user_prefs::blob::cache_main_prefs_snapshot,
        );
        lifecycle::register_prefs_enqueue_main_hook(|| {
            Box::pin(async {
                crate::stores::user_prefs::sidecar::enqueue_main_from_signals().await;
            })
        });

        lifecycle::register_deleted_events_hook(crate::feeds::cache::purge_deleted_optimistic);
        lifecycle::register_vanished_author_hook(crate::feeds::cache::purge_author_optimistic);
        lifecycle::register_gift_wrap_outcome_hook(
            crate::stores::dms::record_wrap_delivery_outcome,
        );

        nostrblue_core::services::payments::coordinator::register_payment_coordinator_backend(
            Arc::new(crate::services::payments::coordinator::RootPaymentCoordinatorBackend),
        );
        nostrblue_shared_ui::components::emoji_picker::register_emoji_asset_urls(
            EMOJI_CATALOG_ASSET.to_string(),
            EMOJI_SUBDIVISIONS_ASSET.to_string(),
        );
        nostrblue_shared_ui::register_rich_content_renderer(|props| {
            rsx! {
                crate::components::rich_content::RichContent {
                    content: props.content,
                    tags: props.tags,
                    collapsible: props.collapsible,
                    interactive_media: props.interactive_media,
                    author_pubkey: props.author_pubkey,
                    quote_depth: props.quote_depth,
                    ancestor_event_ids: props.ancestor_event_ids,
                }
            }
        });
        nostrblue_shared_ui::register_nostr_uri_renderer(|uri| {
            rsx! {
                crate::components::rich_content::NostrUriRenderer { uri }
            }
        });
        nostrblue_shared_ui::register_share_modal_renderer(|props| {
            rsx! {
                crate::components::ShareModal {
                    target: props.target,
                    show_qr: props.show_qr,
                    on_close: props.on_close,
                }
            }
        });
        nostrblue_shared_ui::register_mobile_menu_trigger_renderer(|| {
            rsx! {
                crate::routes::MobileMenuAvatarTrigger {}
            }
        });
        nostrblue_shared_ui::register_highlight_card_renderer(
            |props| {
                rsx! {
                    crate::components::HighlightCard {
                        event: props.event,
                        compact_context: props.compact_context,
                        show_wot_cue: props.show_wot_cue,
                        show_report_banner: props.show_report_banner,
                        replies_count: props.replies_count,
                        on_comment_created: props.on_comment_created,
                        on_deleted: props.on_deleted,
                    }
                }
            },
            || {
                rsx! {
                    crate::components::HighlightCardSkeleton {}
                }
            },
        );
        nostrblue_shared_ui::register_mini_map_renderer(|props| {
            rsx! {
                crate::components::map::MiniMap {
                    point: props.point,
                    label: props.label,
                    query: props.query,
                }
            }
        });
        nostrblue_shared_ui::register_login_modal_renderer(|props| {
            rsx! {
                crate::components::LoginModal {
                    on_close: props.on_close,
                }
            }
        });
        nostrblue_shared_ui::register_zap_modal_renderer(|props| {
            rsx! {
                crate::components::ZapModal {
                    recipient_pubkey: props.recipient_pubkey,
                    recipient_name: props.recipient_name,
                    lud16: props.lud16,
                    lud06: props.lud06,
                    event_id: props.event_id,
                    initial_amount: props.initial_amount,
                    relay_hints: props.relay_hints,
                    extra_tags: props.extra_tags,
                    min_amount: props.min_amount,
                    max_amount: props.max_amount,
                    lightning_only: props.lightning_only,
                    subtitle: props.subtitle,
                    zap_splits: props.zap_splits,
                    zapraiser_target_sats: props.zapraiser_target_sats,
                    zapraiser_raised_sats: props.zapraiser_raised_sats,
                    target_coordinate: props.target_coordinate,
                    target_kind: props.target_kind,
                    initial_asset: props.initial_asset,
                    on_success: props.on_success,
                    on_close: props.on_close,
                }
            }
        });
        nostrblue_shared_ui::register_attestation_summary_pill_renderer(|props| {
            rsx! {
                crate::components::attestations::AttestationSummaryPill {
                    assertion_ref: props.assertion_ref,
                    assertion_kind: props.assertion_kind,
                    fetch_on_mount: props.fetch_on_mount,
                    compact: props.compact,
                }
            }
        });
        nostrblue_shared_ui::register_content_menu_renderer(|props| {
            use crate::components::content_menu::ContentMenuType as RootKind;
            use nostrblue_shared_ui::ContentMenuType as PortKind;
            let content_type = match props.content_type {
                PortKind::Article => RootKind::Article,
                #[cfg(feature = "marketplace")]
                PortKind::Product => RootKind::Product,
                #[cfg(not(feature = "marketplace"))]
                PortKind::Product => RootKind::Article,
                #[cfg(feature = "places")]
                PortKind::Place => RootKind::Place,
                #[cfg(not(feature = "places"))]
                PortKind::Place => RootKind::Article,
                PortKind::Wiki => RootKind::Wiki,
                PortKind::Recipe => RootKind::Recipe,
                PortKind::Publication => RootKind::Publication,
                PortKind::Citation => RootKind::Citation,
            };
            rsx! {
                crate::components::content_menu::ContentMenu {
                    content_type,
                    author_pubkey: props.author_pubkey,
                    naddr: props.naddr,
                    event_id: props.event_id,
                    title: props.title,
                    assertion_ref: props.assertion_ref,
                }
            }
        });
        nostrblue_shared_ui::register_pin_save_button_renderer(|props| {
            use crate::stores::pin_boards_store::PinReference as RootPinRef;
            use nostrblue_shared_ui::PinReferencePort as PortPinRef;
            let reference = match props.reference {
                PortPinRef::Event { id, relay_hint } => RootPinRef::Event { id, relay_hint },
                PortPinRef::Coordinate {
                    address,
                    relay_hint,
                } => RootPinRef::Coordinate {
                    address,
                    relay_hint,
                },
                PortPinRef::External { content, hint } => RootPinRef::External { content, hint },
            };
            rsx! {
                crate::components::PinSaveButton {
                    content_type: props.content_type,
                    reference,
                    title: props.title,
                    image: props.image,
                    geo: props.geo,
                    domain_preset: props.domain_preset,
                    initial_tags: props.initial_tags,
                    label: props.label,
                    saved_label: props.saved_label,
                    icon_only: props.icon_only,
                    class: props.class,
                }
            }
        });
        nostrblue_shared_ui::register_domain_boards_rail_renderer(|props| {
            rsx! {
                crate::components::DomainBoardsRail {
                    domain: props.domain,
                    heading: props.heading,
                    subtitle: props.subtitle,
                    limit: props.limit,
                    hide_when_empty: props.hide_when_empty,
                }
            }
        });
        #[cfg(feature = "scruple")]
        nostrblue_shared_ui::register_scruplepay_checkout_modal_renderer(|props| {
            rsx! {
                crate::components::scruple::ScruplePayCheckoutModal {
                    open: props.open,
                    origin: props.origin,
                    invoice_id: props.invoice_id,
                    on_close: props.on_close,
                    on_settled: props.on_settled,
                }
            }
        });

        lifecycle::register_playback_port(Arc::new(RootPlaybackPort));
        lifecycle::register_ai_nostr_tools_host_port(Arc::new(RootAiNostrToolsHostPort));
        lifecycle::register_dms_action_port(Arc::new(RootDmsActionPort));
        lifecycle::register_shop_wallet_settlement_port(Arc::new(RootShopWalletSettlementPort));

        #[cfg(feature = "cashu")]
        lifecycle::register_cashu_ecash_port(Arc::new(RootCashuEcashPort));

        #[cfg(feature = "ai_chat")]
        nostrblue_ai_chat::init();

        #[cfg(feature = "scripture")]
        nostrblue_faith::init();

        #[cfg(feature = "marketplace")]
        nostrblue_shop::init();

        #[cfg(feature = "cashu")]
        {
            lifecycle::register_cashu_reclaim_hook(cashu_reclaim_proof);
            lifecycle::register_cashu_blossom_pay_hook(cashu_blossom_pay);
        }

        #[cfg(feature = "mostro")]
        lifecycle::register_p2p_relays_provider(|| {
            crate::stores::mostro::try_get_node_config()
                .map(|cfg| cfg.relays)
                .unwrap_or_default()
        });

        #[cfg(feature = "chess")]
        lifecycle::register_chess_relays_provider(
            crate::stores::chess::chess_config::chess_relay_urls,
        );

        #[cfg(feature = "nests")]
        lifecycle::register_room_relays_provider(|| {
            match crate::stores::social::nest_room_store::NEST_ROOM.try_peek() {
                Ok(state) => state.pool_added_relays.iter().cloned().collect(),
                Err(e) => {
                    log::warn!(
                        "Active-room relay registry unreadable ({}); sweep sees no room relays",
                        e
                    );
                    std::collections::HashSet::new()
                }
            }
        });
    });
}

fn pre_supersede() -> lifecycle::LocalBoxFuture<'static, ()> {
    Box::pin(async {
        crate::stores::notifications::stop_realtime_subscription().await;
        crate::stores::user_prefs::sidecar::stop_subscriptions().await;
        if crate::platform::future::with_timeout_ms(
            crate::stores::user_prefs::sidecar::flush_all(),
            5_000,
        )
        .await
        .is_err()
        {
            log::warn!("Timed out flushing user_prefs before session teardown (5s)");
            crate::stores::user_prefs::save::reset_in_flight();
        }
        crate::stores::user_prefs::save::discard_pending();
    })
}

fn pre_clear_auth() -> lifecycle::LocalBoxFuture<'static, ()> {
    Box::pin(async {
        #[cfg(feature = "spark")]
        crate::stores::spark::disconnect_wallet().await;
        #[cfg(feature = "mostro")]
        crate::stores::mostro::client::unregister_monitors().await;
    })
}

fn post_logout_async(
    _outgoing_pubkey: Option<String>,
) -> lifecycle::LocalBoxFuture<'static, Result<(), String>> {
    Box::pin(async move {
        crate::stores::account_reset::reset_all_account_state_async().await;
        Ok(())
    })
}

fn login_start_sync() {
    crate::stores::user_prefs::migration::mark_load_scheduled();
    crate::stores::onboarding::init_for_active_account();
    crate::stores::notifications::load_checked_at();
}

fn login_settle(generation: u64) {
    let _guard = crate::stores::user_prefs::migration::SettleOnExit::new(generation);
}

fn login_post_relays(generation: u64) -> lifecycle::LocalBoxFuture<'static, ()> {
    Box::pin(async move {
        crate::stores::user_prefs::migration::load_preferences().await;
        #[cfg(not(any(feature = "cashu", feature = "scruple", feature = "bch", feature = "spark")))]
        let _ = generation;
        #[cfg(any(feature = "cashu", feature = "scruple", feature = "bch", feature = "spark"))]
        if !crate::stores::auth_store::session_current(generation) {
            return;
        }
        #[cfg(feature = "cashu")]
        {
            let settings = crate::stores::settings_store::SETTINGS.read().clone();
            if settings.cashu_wallet_auto_load {
                match crate::stores::cashu::check_terms_accepted().await {
                    Ok(true) => {
                        if !crate::stores::auth_store::session_current(generation) {
                            return;
                        }
                        log::info!("Auto-loading Cashu wallet...");
                        if let Err(e) = crate::stores::cashu::init_wallet().await {
                            log::warn!("Failed to auto-load Cashu wallet: {}", e);
                        }
                    }
                    Ok(false) => {
                        log::debug!("Cashu terms not yet accepted, skipping auto-load");
                    }
                    Err(e) => {
                        log::warn!("Failed to check Cashu terms: {}", e);
                    }
                }
            }
        }
        #[cfg(feature = "scruple")]
        {
            if !crate::stores::auth_store::session_current(generation) {
                return;
            }
            use crate::stores::scruple::ScrupleWalletStoreStoreExt;
            let auto_load = crate::stores::scruple::SCRUPLE_WALLET
                .resolve()
                .prefs()
                .peek()
                .auto_load;
            if auto_load && crate::stores::scruple::check_terms_accepted() {
                log::info!("Auto-loading opted-in Scruple wallet...");
                if let Err(e) = crate::stores::scruple::init_wallet().await {
                    log::warn!("Failed to auto-load Scruple wallet: {e}");
                }
            }
        }
        #[cfg(feature = "bch")]
        {
            if !crate::stores::auth_store::session_current(generation) {
                return;
            }
            use crate::stores::bch::BchWalletStoreStoreExt;
            let auto_load = crate::stores::bch::BCH_WALLET
                .resolve()
                .prefs()
                .peek()
                .auto_load;
            if auto_load && crate::stores::bch::check_terms_accepted() {
                log::info!("Auto-loading opted-in Bitcoin Cash wallet...");
                if let Err(e) = crate::stores::bch::init_wallet().await {
                    log::warn!("Failed to auto-load Bitcoin Cash wallet: {e}");
                }
            }
        }
        #[cfg(feature = "spark")]
        {
            if !crate::stores::auth_store::session_current(generation) {
                return;
            }
            use crate::stores::spark::SparkWalletStoreStoreExt;
            let auto_load = crate::stores::spark::SPARK_WALLET
                .resolve()
                .prefs()
                .peek()
                .auto_load;
            let spark_rail_enabled = {
                let settings = crate::stores::settings_store::SETTINGS.peek().clone();
                settings.payments.enabled
                    && settings
                        .payments
                        .enabled_rails
                        .iter()
                        .any(|r| r == nostrblue_protocol::wallet_keys::rail_ids::SPARK)
            };
            if (auto_load || spark_rail_enabled)
                && crate::stores::spark::has_active_spark_key()
                && crate::stores::spark::has_effective_api_key()
                && crate::stores::spark::check_terms_accepted()
            {
                log::info!("Auto-loading Spark Bitcoin Lightning wallet...");
                if let Err(e) = crate::stores::spark::init_wallet().await {
                    log::warn!("Failed to auto-load Spark wallet: {e}");
                }
            }
        }
    })
}

fn login_post_lists(generation: u64) -> lifecycle::LocalBoxFuture<'static, ()> {
    Box::pin(async move {
        crate::stores::notifications::start_realtime_subscription().await;
        if !crate::stores::auth_store::session_current(generation) {
            return;
        }
        #[cfg(feature = "mostro")]
        {
            crate::stores::mostro::client::start_background_trade_monitor().await;
            if !crate::stores::auth_store::session_current(generation) {
                return;
            }
            crate::platform::spawn::spawn_forever_catch_unwind(
                "mostro_cleanup_loops",
                async move {
                    crate::stores::mostro::cleanup::run_all_cleanup_loops().await;
                },
            );
            crate::stores::mostro::notification_store::init_from_cache();
            crate::stores::mostro::chat_read_state::hydrate_unread_counts();
            crate::platform::spawn::spawn_forever_catch_unwind(
                "mostro_notifications_refresh",
                async move {
                    let _ = crate::stores::mostro::notification_store::refresh_from_relays().await;
                },
            );
            if !crate::stores::auth_store::session_current(generation) {
                return;
            }
        }
        crate::stores::user_prefs::sidecar::stop_subscriptions().await;
        if !crate::stores::auth_store::session_current(generation) {
            return;
        }
        crate::stores::user_prefs::sidecar::start_subscriptions().await;
    })
}

fn account_purge_sync(pk: &str) {
    #[cfg(feature = "mostro")]
    crate::stores::mostro::keys::purge_account_storage(pk);
    crate::stores::onboarding::purge_account_funds_storage(pk);
}

fn account_purge_async(pk: String) -> lifecycle::SendBoxFuture<'static, ()> {
    Box::pin(async move {
        #[cfg(feature = "scruple")]
        crate::stores::scruple::purge_account_blobs(&pk).await;
        #[cfg(feature = "bch")]
        crate::stores::bch::purge_account_blobs(&pk).await;
        #[cfg(feature = "spark")]
        crate::stores::spark::purge_account_blobs(&pk).await;
        #[cfg(not(any(feature = "scruple", feature = "bch", feature = "spark")))]
        let _ = pk;
    })
}

fn memory_trim(level: TrimLevel) {
    crate::stores::ui::search_results_cache::invalidate_all();
    match level {
        TrimLevel::Moderate => {
            #[cfg(feature = "places")]
            {
                crate::stores::places_store::trim_places_caches(1_000);
                crate::stores::deflock_store::trim_deflock_caches(2_500);
            }
            #[cfg(feature = "cashu")]
            crate::stores::cashu::nutzap_signals::trim_nutzap_info_cache(500);
            #[cfg(feature = "scruple")]
            crate::stores::scruple::trim_tip_config_cache(500);
            #[cfg(feature = "bch")]
            crate::stores::bch::trim_address_cache(500);
        }
        TrimLevel::Critical => {
            crate::services::aggregation::clear_interaction_counts_cache();
            #[cfg(feature = "places")]
            {
                crate::services::places_directory::clear_cache();
                crate::stores::places_store::trim_places_caches(250);
                crate::stores::deflock_store::trim_deflock_caches(500);
            }
            #[cfg(feature = "cashu")]
            crate::stores::cashu::nutzap_signals::trim_nutzap_info_cache(0);
            #[cfg(feature = "scruple")]
            crate::stores::scruple::trim_tip_config_cache(0);
            #[cfg(feature = "bch")]
            crate::stores::bch::trim_address_cache(0);
        }
    }
}

fn proxy_change() -> lifecycle::LocalBoxFuture<'static, ()> {
    Box::pin(async {
        #[cfg(all(feature = "cashu", not(target_arch = "wasm32")))]
        if let Err(e) = crate::stores::cashu_cdk_bridge::reapply_proxy().await {
            log::warn!("Failed to apply updated proxy to Cashu wallet repository: {e}");
        }
        #[cfg(all(feature = "spark", not(target_arch = "wasm32")))]
        if let Err(e) = crate::stores::spark::reapply_proxy().await {
            log::warn!("Failed to apply updated proxy to Spark wallet transport: {e}");
        }
        #[cfg(all(feature = "bch", not(target_arch = "wasm32")))]
        {
            crate::stores::bch::fulcrum_ws::disconnect_fulcrum_ws();
        }
        #[cfg(all(feature = "scruple", not(target_arch = "wasm32")))]
        {
            crate::stores::scruple::electrum_ws::stop_electrum_ws();
        }
        #[cfg(all(feature = "nests", not(target_arch = "wasm32")))]
        if crate::platform::http::is_full_proxy_active() {
            crate::services::nests_audio::reconnect::disconnect_all_for_proxy().await;
        }
    })
}

#[cfg(feature = "cashu")]
fn cashu_reclaim_proof(
    proof: nostr_blossom::client::BlossomPaymentProof,
) -> lifecycle::LocalBoxFuture<'static, ()> {
    Box::pin(async move {
        match crate::stores::cashu::receive::receive_tokens(proof.proof).await {
            Ok(reclaimed_sats) => {
                log::info!(
                    "Reclaimed {} sats from unconsumed Blossom Cashu payment proof",
                    reclaimed_sats
                );
            }
            Err(e) => {
                log::debug!(
                    "Blossom Cashu proof reclaim did not recover funds (likely already redeemed): {e}"
                );
            }
        }
    })
}

#[cfg(feature = "cashu")]
fn cashu_blossom_pay(
    mints: Vec<String>,
    amount: u64,
) -> lifecycle::LocalBoxFuture<'static, Result<nostr_blossom::client::BlossomPaymentProof, String>> {
    Box::pin(async move {
        let mint = mints
            .iter()
            .find(|m| crate::stores::cashu::get_mint_spendable_balance(m) >= amount)
            .ok_or_else(|| {
                format!(
                    "No accepted mint with sufficient spendable balance. Server accepts: {}",
                    mints.join(", ")
                )
            })?
            .clone();
        let token = crate::stores::cashu::send::send_tokens(mint, amount).await?;
        if !token.starts_with("cashuB") {
            let _ = crate::stores::cashu::receive::receive_tokens(token).await;
            return Err("Wallet produced an unsupported token version".to_string());
        }
        Ok(nostr_blossom::client::BlossomPaymentProof {
            method: "cashu".to_string(),
            proof: token,
        })
    })
}

struct RootPlaybackPort;

fn audio_req_to_music_track(
    req: lifecycle::AudioTrackRequest,
) -> crate::stores::audio::music_player::MusicTrack {
    use crate::stores::audio::nostr_music::TrackSource;
    let source = match req.source {
        lifecycle::AudioSourceMeta::Bible {
            translation,
            book,
            chapter,
            reader,
        } => TrackSource::Bible {
            translation,
            book,
            chapter,
            reader,
        },
        lifecycle::AudioSourceMeta::Quran {
            surah,
            ayah,
            reciter,
        } => TrackSource::Quran {
            reciter,
            surah,
            ayah: Some(ayah),
        },
        lifecycle::AudioSourceMeta::Generic => TrackSource::RssMusic {
            feed_id: 0,
            feed_url: req.audio_url.clone(),
            episode_id: req.id.parse::<u64>().unwrap_or(0),
            album_title: req.album.clone().unwrap_or_default(),
            artist: Some(req.artist.clone()),
        },
    };
    crate::stores::audio::music_player::MusicTrack {
        id: req.id,
        title: req.title,
        artist: req.artist,
        album: req.album,
        media_url: req.audio_url,
        album_art_url: req.cover_url,
        artist_art_url: None,
        duration: req.duration_secs.map(|d| d as u32),
        artist_id: None,
        album_id: None,
        artist_npub: None,
        source,
        msat_total: None,
        created_at: None,
        is_podcast: req.is_podcast,
        is_live_stream: false,
        value_block: None,
        chapters_url: None,
        transcripts: Vec::new(),
        description: None,
        alternate_enclosures: Vec::new(),
    }
}

impl lifecycle::PlaybackCommandPort for RootPlaybackPort {
    fn play_track(&self, req: lifecycle::AudioTrackRequest) {
        crate::stores::audio::music_player::play_track(audio_req_to_music_track(req), None, None);
    }

    fn play_track_at(
        &self,
        req: lifecycle::AudioTrackRequest,
        queue: Option<Vec<lifecycle::AudioTrackRequest>>,
        start_index: Option<usize>,
        start_secs: f64,
    ) {
        let q = queue.map(|v| v.into_iter().map(audio_req_to_music_track).collect());
        crate::stores::audio::music_player::play_track_at(
            audio_req_to_music_track(req),
            q,
            start_index,
            start_secs,
        );
    }

    fn play_or_toggle(
        &self,
        req: lifecycle::AudioTrackRequest,
        queue: Option<Vec<lifecycle::AudioTrackRequest>>,
        start_index: Option<usize>,
    ) {
        let q = queue.map(|v| v.into_iter().map(audio_req_to_music_track).collect());
        crate::stores::audio::music_player::play_or_toggle_track(
            audio_req_to_music_track(req),
            q,
            start_index,
        );
    }

    fn play_track_with_queue(
        &self,
        req: lifecycle::AudioTrackRequest,
        queue: Option<Vec<lifecycle::AudioTrackRequest>>,
        start_index: Option<usize>,
    ) {
        let q = queue.map(|v| v.into_iter().map(audio_req_to_music_track).collect());
        crate::stores::audio::music_player::play_track(
            audio_req_to_music_track(req),
            q,
            start_index,
        );
    }

    fn append_to_queue(&self, tracks: Vec<lifecycle::AudioTrackRequest>) {
        crate::stores::audio::music_player::append_to_playlist(
            tracks.into_iter().map(audio_req_to_music_track).collect(),
        );
    }

    fn set_active_markers(&self, track_id: String, markers: Vec<lifecycle::PlaybackMarker>) {
        let converted = markers
            .into_iter()
            .map(|m| crate::stores::audio::music_player::PlayerMarker {
                start_time: m.start_time,
                title: m.title,
                img: m.img,
                url: m.url,
                is_verse: m.is_verse,
            })
            .collect();
        crate::stores::audio::music_player::set_active_markers(track_id, converted);
    }

    fn set_stop_at_end(&self, stop_at_end: bool) {
        crate::stores::audio::music_player::MUSIC_PLAYER
            .write()
            .stop_at_end = stop_at_end;
    }

    fn pause(&self) {
        crate::stores::audio::music_player::pause_if_playing();
    }

    fn toggle_play_pause(&self) {
        crate::stores::audio::music_player::toggle_play();
    }

    fn seek_to(&self, position_secs: f64) {
        crate::stores::audio::music_player::seek_to(position_secs);
    }

    fn is_playing_id(&self, id: &str) -> bool {
        let state = crate::stores::audio::music_player::MUSIC_PLAYER.peek();
        state.is_playing
            && state
                .current_track
                .as_ref()
                .is_some_and(|t| t.id == id)
    }
}

#[cfg(feature = "cashu")]
struct RootCashuEcashPort;

#[cfg(feature = "cashu")]
impl lifecycle::CashuEcashPort for RootCashuEcashPort {
    fn get_mints_with_balances(&self) -> Vec<(String, u64)> {
        crate::stores::cashu::mint_mgmt::get_mints()
            .into_iter()
            .map(|m| {
                let bal = crate::stores::cashu::mint_mgmt::get_mint_spendable_balance(&m);
                (m, bal)
            })
            .collect()
    }

    fn send_tokens(
        &self,
        mint: String,
        amount: u64,
    ) -> lifecycle::LocalBoxFuture<'static, Result<String, String>> {
        Box::pin(async move { crate::stores::cashu::send::send_tokens(mint, amount).await })
    }

    fn receive_tokens(
        &self,
        token: String,
    ) -> lifecycle::LocalBoxFuture<'static, Result<u64, String>> {
        Box::pin(async move { crate::stores::cashu::receive::receive_tokens(token).await })
    }
}

struct RootAiNostrToolsHostPort;

impl lifecycle::AiNostrToolsHostPort for RootAiNostrToolsHostPort {
    fn fetch_interaction_counts(
        &self,
        event_id: nostr::event::EventId,
        timeout_secs: u64,
    ) -> lifecycle::LocalBoxFuture<'static, Result<serde_json::Value, String>> {
        Box::pin(async move {
            let counts_map = crate::services::aggregation::fetch_interaction_counts_batch(
                vec![event_id],
                std::time::Duration::from_secs(timeout_secs),
            )
            .await
            .map_err(|e| e.to_string())?;
            let hex_id = event_id.to_hex();
            let Some(counts) = counts_map.get(&hex_id) else {
                return Ok(serde_json::json!({
                    "replies": 0,
                    "likes": 0,
                    "reposts": 0,
                    "zaps": 0,
                    "zap_amount_sats": 0,
                }));
            };
            Ok(serde_json::json!({
                "replies": counts.replies,
                "likes": counts.likes,
                "reposts": counts.reposts,
                "zaps": counts.zaps,
                "zap_amount_sats": counts.zap_amount_sats,
            }))
        })
    }

    fn prime_zap_recipient_pubkeys(
        &self,
        pubkeys: Vec<nostr::key::PublicKey>,
    ) -> lifecycle::LocalBoxFuture<'static, ()> {
        Box::pin(async move {
            crate::services::aggregation::prime_zap_recipient_pubkeys(&pubkeys).await;
        })
    }

    fn search_notes(
        &self,
        query: String,
        limit: usize,
    ) -> lifecycle::LocalBoxFuture<'static, Result<serde_json::Value, String>> {
        Box::pin(async move {
            use nostr::nips::nip19::ToBech32;
            let contacts = crate::services::search::profile_search::get_contact_pubkeys().await;
            let results =
                crate::services::search::content_search::search_text_notes(&query, limit, &contacts)
                    .await?;
            let notes: Vec<serde_json::Value> = results
                .iter()
                .map(|r| {
                    let e = &r.event;
                    let author_npub = e
                        .pubkey
                        .to_bech32()
                        .unwrap_or_else(|_| e.pubkey.to_string());
                    let event_id_note = e.id.to_bech32().unwrap_or_else(|_| e.id.to_string());
                    serde_json::json!({
                        "id": event_id_note,
                        "author": author_npub,
                        "created_at": crate::utils::time::to_human_datetime(e.created_at),
                        "content": e.content,
                    })
                })
                .collect();
            Ok(serde_json::json!({"notes": notes, "count": notes.len()}))
        })
    }

    fn search_profiles(
        &self,
        query: String,
        limit: usize,
    ) -> lifecycle::LocalBoxFuture<'static, Result<serde_json::Value, String>> {
        Box::pin(async move {
            use nostr::nips::nip19::ToBech32;
            let results =
                crate::services::search::profile_search::search_profiles(&query, limit, true)
                    .await?;
            let profiles: Vec<serde_json::Value> = results
                .iter()
                .map(|r| {
                    let npub = r
                        .pubkey
                        .to_bech32()
                        .unwrap_or_else(|_| r.pubkey.to_string());
                    serde_json::json!({
                        "pubkey": npub,
                        "name": r.name,
                        "display_name": r.display_name,
                        "picture": r.picture,
                        "nip05": r.nip05,
                    })
                })
                .collect();
            Ok(serde_json::json!({"profiles": profiles, "count": profiles.len()}))
        })
    }

    fn fetch_attestations(
        &self,
        assertion_ref: nostrblue_protocol::attestations::AssertionRef,
    ) -> lifecycle::LocalBoxFuture<'static, Result<serde_json::Value, String>> {
        Box::pin(async move {
            use nostr::nips::nip19::ToBech32;
            let records =
                crate::stores::social::attestation_store::fetch_attestations_for_ref(
                    &assertion_ref,
                )
                .await?;
            let now = crate::platform::timestamp::now_secs();
            let items: Vec<serde_json::Value> = records
                .into_iter()
                .map(|rec| {
                    let att_npub = nostr::key::PublicKey::from_hex(&rec.parsed.attestor_pubkey)
                        .ok()
                        .and_then(|pk| pk.to_bech32().ok())
                        .unwrap_or_else(|| rec.parsed.attestor_pubkey.clone());
                    let validity = rec.parsed.effective_validity(now, None);
                    serde_json::json!({
                        "event_id": rec.parsed.event_id,
                        "d_tag": rec.parsed.d_tag,
                        "attestor_npub": att_npub,
                        "attestor_pubkey": rec.parsed.attestor_pubkey,
                        "declared_status": rec.parsed.status.map(|s| s.as_str()),
                        "effective_validity": format!("{validity:?}"),
                        "valid_from": rec.parsed.valid_from,
                        "valid_to": rec.parsed.valid_to,
                        "expiration": rec.parsed.expiration,
                        "created_at": rec.parsed.created_at,
                        "reasoning": rec.parsed.content,
                    })
                })
                .collect();
            Ok(serde_json::json!({
                "target": assertion_ref.canonical_key(),
                "count": items.len(),
                "attestations": items,
            }))
        })
    }

    fn resolve_trusted_attestors(
        &self,
        pubkey_hex: String,
        assertion_kind: u16,
    ) -> lifecycle::LocalBoxFuture<'static, Result<serde_json::Value, String>> {
        Box::pin(async move {
            use nostr::nips::nip19::ToBech32;
            let pk = nostr::key::PublicKey::from_hex(&pubkey_hex)
                .map_err(|e| format!("Invalid pubkey: {e}"))?;
            let reasons = crate::stores::social::attestation_store::resolve_trusted_attestors(
                &pubkey_hex,
                assertion_kind,
            )
            .await?;
            let entries: Vec<serde_json::Value> = reasons
                .into_iter()
                .map(|r| {
                    let npub = nostr::key::PublicKey::from_hex(&r.attestor_pubkey)
                        .ok()
                        .and_then(|p| p.to_bech32().ok())
                        .unwrap_or_else(|| r.attestor_pubkey.clone());
                    serde_json::json!({
                        "npub": npub,
                        "pubkey": r.attestor_pubkey,
                        "via_direct_list": r.via_direct_list,
                        "provider_pubkeys": r.provider_pubkeys,
                    })
                })
                .collect();
            Ok(serde_json::json!({
                "subject_npub": pk.to_bech32().unwrap_or(pubkey_hex),
                "assertion_kind": assertion_kind,
                "count": entries.len(),
                "trusted_attestors": entries,
            }))
        })
    }
}

struct RootDmsActionPort;

impl lifecycle::DmsActionPort for RootDmsActionPort {
    fn open_conversation_with(&self, pubkey: String) {
        crate::stores::dms::open_conversation_with(pubkey);
    }

    fn get_dm_draft_peek(&self, pubkey: &str) -> String {
        crate::stores::dms::get_dm_draft_peek(pubkey)
    }

    fn set_dm_draft(&self, pubkey: &str, draft: String) {
        crate::stores::dms::set_dm_draft(pubkey, draft);
    }

    fn inbox_relay_urls_for(
        &self,
        pubkey: nostr::key::PublicKey,
    ) -> lifecycle::LocalBoxFuture<'static, Vec<String>> {
        Box::pin(async move {
            let Some(client) = crate::stores::nostr_client::get_client() else {
                return Vec::new();
            };
            crate::stores::social::dms::inbox_relay_urls_for(&client, pubkey)
                .await
                .into_iter()
                .map(|u| u.to_string())
                .collect()
        })
    }
}

struct RootShopWalletSettlementPort;

impl lifecycle::ShopWalletSettlementPort for RootShopWalletSettlementPort {
    fn fetch_recipient_nutzap_target(
        &self,
        pubkey: String,
    ) -> lifecycle::LocalBoxFuture<'static, Option<lifecycle::CashuNutzapTarget>> {
        Box::pin(async move {
            #[cfg(feature = "cashu")]
            {
                let info = crate::stores::cashu::fetch_nutzap_info(&pubkey).await.ok()?;
                let sat_mints: Vec<String> = info
                    .mints
                    .into_iter()
                    .filter(|m| m.unit.eq_ignore_ascii_case("sat"))
                    .map(|m| m.url)
                    .collect();
                let p2pk_pubkey = (!sat_mints.is_empty() && !info.p2pk_pubkey.is_empty())
                    .then_some(info.p2pk_pubkey);
                Some(lifecycle::CashuNutzapTarget {
                    sat_mints,
                    p2pk_pubkey,
                })
            }
            #[cfg(not(feature = "cashu"))]
            {
                let _ = pubkey;
                None
            }
        })
    }

    fn get_own_cashu_mints(&self) -> Vec<String> {
        #[cfg(feature = "cashu")]
        {
            crate::stores::cashu::get_mints()
        }
        #[cfg(not(feature = "cashu"))]
        {
            Vec::new()
        }
    }

    fn create_cashu_mint_quote(
        &self,
        mint_url: String,
        amount_sats: u64,
        memo: Option<String>,
    ) -> lifecycle::LocalBoxFuture<'static, Result<String, String>> {
        Box::pin(async move {
            #[cfg(feature = "cashu")]
            {
                let quote =
                    crate::stores::cashu::lightning::create_mint_quote(mint_url, amount_sats, memo)
                        .await?;
                Ok(quote.invoice)
            }
            #[cfg(not(feature = "cashu"))]
            {
                let _ = (mint_url, amount_sats, memo);
                Err("Cashu wallet is not enabled".to_string())
            }
        })
    }

    fn validate_and_claim_seller_cashu_token(
        &self,
        token: String,
        expected_sats: u64,
    ) -> lifecycle::LocalBoxFuture<'static, Result<u64, String>> {
        Box::pin(async move {
            #[cfg(feature = "cashu")]
            {
                let accepted_mints = crate::stores::cashu::receive::seller_accepted_cashu_mints();
                crate::stores::cashu::receive::validate_seller_cashu_token_meta(
                    &token,
                    expected_sats,
                    &accepted_mints,
                )?;
                crate::stores::cashu::receive_tokens(token).await
            }
            #[cfg(not(feature = "cashu"))]
            {
                let _ = (token, expected_sats);
                Err("Cashu wallet is not enabled".to_string())
            }
        })
    }

    fn is_bch_wallet_ready(&self) -> bool {
        #[cfg(feature = "bch")]
        {
            crate::stores::bch::is_wallet_ready()
        }
        #[cfg(not(feature = "bch"))]
        {
            false
        }
    }

    fn allocate_bch_receive_address(
        &self,
    ) -> lifecycle::LocalBoxFuture<'static, Result<String, String>> {
        Box::pin(async move {
            #[cfg(feature = "bch")]
            {
                crate::stores::bch::allocate_receive_address().await
            }
            #[cfg(not(feature = "bch"))]
            {
                Err("Bitcoin Cash wallet is not enabled".to_string())
            }
        })
    }

    fn all_own_bch_receive_addresses(&self) -> Vec<String> {
        #[cfg(feature = "bch")]
        {
            crate::stores::bch::all_own_receive_addresses()
        }
        #[cfg(not(feature = "bch"))]
        {
            Vec::new()
        }
    }

    fn fetch_recipient_bch_address(
        &self,
        pubkey: String,
    ) -> lifecycle::LocalBoxFuture<'static, Option<String>> {
        Box::pin(async move {
            #[cfg(feature = "bch")]
            {
                crate::stores::bch::fetch_recipient_bch_info(&pubkey, false)
                    .await
                    .and_then(|info| info.primary_address().map(str::to_string))
            }
            #[cfg(not(feature = "bch"))]
            {
                let _ = pubkey;
                None
            }
        })
    }

    fn verify_bch_payment(
        &self,
        txid: String,
        addrs: Vec<String>,
        expected_sats: u64,
        min_ts: Option<u64>,
        check_dsproof: bool,
    ) -> lifecycle::LocalBoxFuture<'static, Result<lifecycle::BchPaymentVerification, String>> {
        Box::pin(async move {
            #[cfg(feature = "bch")]
            {
                let v = crate::stores::bch::verify_bch_payment(
                    &txid,
                    &addrs,
                    expected_sats,
                    min_ts,
                    check_dsproof,
                )
                .await?;
                Ok(lifecycle::BchPaymentVerification {
                    paid_sats: v.paid_sats,
                    confirmations: v.confirmations,
                    confirmed: v.confirmed,
                    double_spend_detected: v.double_spend_detected,
                })
            }
            #[cfg(not(feature = "bch"))]
            {
                let _ = (txid, addrs, expected_sats, min_ts, check_dsproof);
                Err("Bitcoin Cash wallet is not enabled".to_string())
            }
        })
    }

    fn is_scruple_wallet_ready(&self) -> bool {
        #[cfg(feature = "scruple")]
        {
            crate::stores::scruple::is_wallet_ready()
        }
        #[cfg(not(feature = "scruple"))]
        {
            false
        }
    }

    fn merchant_scruple_wallet_info(&self) -> Option<lifecycle::ScrupleMerchantWalletInfo> {
        #[cfg(feature = "scruple")]
        {
            use crate::stores::scruple::{ScrupleWalletStoreStoreExt, SCRUPLE_WALLET};
            let store = SCRUPLE_WALLET.resolve();
            let federations = store
                .federations()
                .read()
                .iter()
                .map(|f| (f.federation_id.clone(), String::new()))
                .collect();
            let tip_sqisign_pk = store.tip_sqisign_pk().read().clone();
            let current_l1_address = store.current_l1_address().read().clone();
            let has_scruplepay_connector = store.scruplepay_connector().read().is_some();
            Some(lifecycle::ScrupleMerchantWalletInfo {
                federations,
                tip_sqisign_pk,
                current_l1_address,
                has_scruplepay_connector,
            })
        }
        #[cfg(not(feature = "scruple"))]
        {
            None
        }
    }

    fn fetch_recipient_scruple_tip_info(
        &self,
        pubkey: String,
    ) -> lifecycle::LocalBoxFuture<'static, Option<lifecycle::ScrupleRecipientTipInfo>> {
        Box::pin(async move {
            #[cfg(feature = "scruple")]
            {
                let cfg = crate::stores::scruple::fetch_tip_config(&pubkey, false)
                    .await
                    .ok()??;
                let federations = cfg
                    .mints
                    .iter()
                    .map(|f| (f.fed_id.clone(), f.gateway_url.clone()))
                    .collect();
                let active_sqisign_pk = (!cfg.active_sqisign_pk.is_empty())
                    .then_some(cfg.active_sqisign_pk);
                Some(lifecycle::ScrupleRecipientTipInfo {
                    federations,
                    active_sqisign_pk,
                })
            }
            #[cfg(not(feature = "scruple"))]
            {
                let _ = pubkey;
                None
            }
        })
    }

    fn create_merchant_scruplepay_invoice(
        &self,
        order_id: String,
        amount_grains: u64,
        memo: String,
    ) -> lifecycle::LocalBoxFuture<'static, Result<(String, String), String>> {
        Box::pin(async move {
            #[cfg(feature = "scruple")]
            {
                crate::stores::scruple::scruplepay::create_merchant_scruplepay_invoice(
                    &order_id,
                    amount_grains,
                    &memo,
                )
                .await
            }
            #[cfg(not(feature = "scruple"))]
            {
                let _ = (order_id, amount_grains, memo);
                Err("Scruple wallet is not enabled".to_string())
            }
        })
    }

    fn extract_scruple_token_nullifiers_offline(&self, token: &str) -> Vec<String> {
        #[cfg(feature = "scruple")]
        {
            crate::stores::scruple::extract_token_nullifiers_offline(token)
        }
        #[cfg(not(feature = "scruple"))]
        {
            let _ = token;
            Vec::new()
        }
    }

    fn receive_scruple_ecash_for_settlement(
        &self,
        token: String,
        expected_grains: u64,
        accepted_feds: Vec<String>,
        excluded_nullifiers: Vec<String>,
    ) -> lifecycle::LocalBoxFuture<'static, Result<u64, String>> {
        Box::pin(async move {
            #[cfg(feature = "scruple")]
            {
                let note = crate::stores::scruple::receive_ecash_token_for_settlement(
                    &token,
                    expected_grains,
                    &accepted_feds,
                    &excluded_nullifiers,
                )
                .await?;
                Ok(note.amount)
            }
            #[cfg(not(feature = "scruple"))]
            {
                let _ = (token, expected_grains, accepted_feds, excluded_nullifiers);
                Err("Scruple wallet is not enabled".to_string())
            }
        })
    }

    fn verify_scruple_l1_payment(
        &self,
        txid: String,
        addr: String,
        expected_grains: u64,
        min_ts: Option<i64>,
        excluded_txids: Vec<String>,
    ) -> lifecycle::LocalBoxFuture<'static, Result<Option<(u64, bool)>, String>> {
        Box::pin(async move {
            #[cfg(feature = "scruple")]
            {
                crate::stores::scruple::verify_l1_payment_with_constraints(
                    &txid,
                    &addr,
                    expected_grains,
                    min_ts,
                    &excluded_txids,
                )
                .await
            }
            #[cfg(not(feature = "scruple"))]
            {
                let _ = (txid, addr, expected_grains, min_ts, excluded_txids);
                Err("Scruple wallet is not enabled".to_string())
            }
        })
    }

    fn verify_scruple_l1_payment_detailed(
        &self,
        txid: String,
        addr: String,
        expected_grains: u64,
        min_ts: Option<i64>,
        excluded_txids: Vec<String>,
    ) -> lifecycle::LocalBoxFuture<'static, Result<Option<lifecycle::ScrupleL1Verification>, String>> {
        Box::pin(async move {
            #[cfg(feature = "scruple")]
            {
                let opt = crate::stores::scruple::verify_l1_payment_detailed_with_constraints(
                    &txid,
                    &addr,
                    expected_grains,
                    min_ts,
                    &excluded_txids,
                )
                .await?;
                Ok(opt.map(|v| lifecycle::ScrupleL1Verification {
                    paid_grains: v.paid_grains,
                    confirmations: v.confirmations,
                    double_spend_detected: v.double_spend_detected,
                    spv_merkle_verified: v.spv_merkle_verified,
                }))
            }
            #[cfg(not(feature = "scruple"))]
            {
                let _ = (txid, addr, expected_grains, min_ts, excluded_txids);
                Err("Scruple wallet is not enabled".to_string())
            }
        })
    }
}
