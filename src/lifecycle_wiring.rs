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
const LOCALE_ES_ASSET: Asset = asset!("/assets/locales/es.json");
const LOCALE_IT_ASSET: Asset = asset!("/assets/locales/it.json");
const LOCALE_DE_ASSET: Asset = asset!("/assets/locales/de.json");
const LOCALE_FR_ASSET: Asset = asset!("/assets/locales/fr.json");
const LOCALE_AR_ASSET: Asset = asset!("/assets/locales/ar.json");
const LOCALE_PT_ASSET: Asset = asset!("/assets/locales/pt.json");
const LOCALE_JA_ASSET: Asset = asset!("/assets/locales/ja.json");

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
        lifecycle::register_prefs_publish_now_hook(|| {
            Box::pin(async {
                crate::stores::user_prefs::sidecar::publish_main_now().await
            })
        });

        lifecycle::register_deleted_events_hook(crate::feeds::cache::purge_deleted_optimistic);
        lifecycle::register_vanished_author_hook(crate::feeds::cache::purge_author_optimistic);
        lifecycle::register_gift_wrap_outcome_hook(
            crate::stores::dms::record_wrap_delivery_outcome,
        );
        lifecycle::register_marmot_group_send_outcome_hook(
            crate::stores::social::marmot_store::handle_group_send_outcome,
        );

        nostrblue_core::services::payments::coordinator::register_payment_coordinator_backend(
            Arc::new(crate::services::payments::coordinator::RootPaymentCoordinatorBackend),
        );
        nostrblue_core::utils::nips_registry::registry::register_nips_docs_dir_url(
            crate::utils::nips_registry::registry::docs_dir_url(),
        );
        nostrblue_shared_ui::components::emoji_picker::register_emoji_asset_urls(
            EMOJI_CATALOG_ASSET.to_string(),
            EMOJI_SUBDIVISIONS_ASSET.to_string(),
        );
        {
            use nostrblue_core::stores::ui::i18n::{register_locale_asset_url, Locale};
            register_locale_asset_url(Locale::Es, LOCALE_ES_ASSET.to_string());
            register_locale_asset_url(Locale::It, LOCALE_IT_ASSET.to_string());
            register_locale_asset_url(Locale::De, LOCALE_DE_ASSET.to_string());
            register_locale_asset_url(Locale::Fr, LOCALE_FR_ASSET.to_string());
            register_locale_asset_url(Locale::Ar, LOCALE_AR_ASSET.to_string());
            register_locale_asset_url(Locale::Pt, LOCALE_PT_ASSET.to_string());
            register_locale_asset_url(Locale::Ja, LOCALE_JA_ASSET.to_string());
        }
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
        nostrblue_shared_ui::register_reply_composer_renderer(|props| {
            rsx! {
                crate::components::ReplyComposer {
                    target: props.target,
                    root_event: props.root_event,
                    on_close: props.on_close,
                    on_success: props.on_success,
                }
            }
        });
        nostrblue_shared_ui::register_nostr_mention_dialog_renderer(|props| {
            let on_select = props.on_select;
            rsx! {
                crate::components::NostrMentionDialog {
                    open: props.open,
                    on_select: move |sel: crate::components::MentionSelection| {
                        on_select.call(nostrblue_shared_ui::MentionSelection { uri: sel.uri });
                    },
                }
            }
        });
        nostrblue_shared_ui::register_event_reaction_button_renderer(|props| {
            rsx! {
                RootEventReactionButton {
                    event_id: props.event_id,
                    author_pubkey: props.author_pubkey,
                    has_signer: props.has_signer,
                    icon_class: props.icon_class,
                    button_class: props.button_class,
                    count_class: props.count_class,
                    pill_style: props.pill_style,
                    min_like_count: props.min_like_count,
                }
            }
        });
        nostrblue_shared_ui::register_coordinate_comments_section_renderer(|props| {
            rsx! {
                RootCoordinateCommentsSection {
                    root: props.root,
                    coordinate: props.coordinate,
                    reply_root: props.reply_root,
                    pending_reply: props.pending_reply,
                    on_count_change: props.on_count_change,
                    cached_muted_posts: props.cached_muted_posts,
                    cached_blocked_users: props.cached_blocked_users,
                    cached_muted_words: props.cached_muted_words,
                    trailing: props.trailing,
                }
            }
        });
        nostrblue_shared_ui::register_pin_to_board_modal_renderer(|props| {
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
                crate::components::board::item_selector::PinToBoardModal {
                    content_type: props.content_type,
                    reference,
                    title: props.title,
                    image: props.image,
                    geo: props.geo,
                    domain_preset: props.domain_preset,
                    initial_tags: props.initial_tags,
                    on_close: props.on_close,
                    on_success: props.on_success,
                }
            }
        });
        nostrblue_shared_ui::register_target_pinned_checker(|port_ref| {
            use crate::stores::pin_boards_store::{
                is_target_pinned_reactive, PinReference as RootPinRef,
            };
            use nostrblue_shared_ui::PinReferencePort as PortPinRef;
            let root_ref = match port_ref {
                PortPinRef::Event { id, relay_hint } => RootPinRef::Event {
                    id: id.clone(),
                    relay_hint: relay_hint.clone(),
                },
                PortPinRef::Coordinate {
                    address,
                    relay_hint,
                } => RootPinRef::Coordinate {
                    address: address.clone(),
                    relay_hint: relay_hint.clone(),
                },
                PortPinRef::External { content, hint } => RootPinRef::External {
                    content: content.clone(),
                    hint: hint.clone(),
                },
            };
            is_target_pinned_reactive(&root_ref.d_tag_value())
        });

        #[cfg(any(
            feature = "cashu",
            feature = "mostro",
            feature = "scruple",
            feature = "bch",
            feature = "btc",
            feature = "spark"
        ))]
        nostrblue_shared_ui::register_terms_acceptance_modal_renderer(|props| {
            use crate::components::terms_acceptance_modal::{Terms, TermsAcceptanceModal};
            use nostrblue_shared_ui::TermsPort;
            let terms = match props.terms {
                #[cfg(feature = "cashu")]
                TermsPort::Cashu => Some(Terms::CashuWallet),
                #[cfg(feature = "scruple")]
                TermsPort::Scruple => Some(Terms::ScrupleWallet),
                #[cfg(feature = "bch")]
                TermsPort::Bch => Some(Terms::BchWallet),
                #[cfg(feature = "spark")]
                TermsPort::Spark => Some(Terms::SparkWallet),
                #[cfg(feature = "mostro")]
                TermsPort::MostroTrading => Some(Terms::MostroTrading),
                #[allow(unreachable_patterns)]
                _ => None,
            };
            match terms {
                Some(terms) => rsx! {
                    TermsAcceptanceModal {
                        terms,
                        on_accept: props.on_accept,
                    }
                },
                None => rsx! {},
            }
        });
        nostrblue_shared_ui::register_settings_shell_renderer(|props| {
            use crate::routes::settings::catalog::SettingsCategory;
            use nostrblue_shared_ui::SettingsCategoryPort as PortCat;
            let active_category = match props.active_category {
                PortCat::Account => SettingsCategory::Account,
                PortCat::Payments => SettingsCategory::Payments,
                PortCat::Relays | PortCat::Privacy => SettingsCategory::RelaysPrivacy,
                PortCat::Media | PortCat::Ai => SettingsCategory::Apps,
                PortCat::Appearance => SettingsCategory::Appearance,
                PortCat::Content => SettingsCategory::TrustSafety,
                PortCat::Notifications => SettingsCategory::Notifications,
                PortCat::Downloads => SettingsCategory::System,
            };
            let back_to = props.back_to.and_then(|target| match target {
                NavigationTarget::Internal(s) => s.parse::<crate::routes::Route>().ok(),
                NavigationTarget::External(_) => None,
            });
            rsx! {
                crate::routes::settings::shell::SettingsShell {
                    active_category,
                    page_title: props.page_title,
                    page_subtitle: props.page_subtitle,
                    back_to,
                    header_right: props.header_right,
                    {props.children}
                }
            }
        });

        #[cfg(feature = "marketplace")]
        nostrblue_shared_ui::register_shop_product_card_renderer(|props| {
            rsx! {
                crate::routes::shop_split::ProductCardLazy {
                    product: props.product,
                }
            }
        });
        nostrblue_shared_ui::register_live_stream_recipe_panel_renderer(|props| {
            rsx! {
                crate::routes::extras_split::LiveStreamRecipePanelLazy { coord: props.coord }
            }
        });
        nostrblue_shared_ui::register_poll_card_renderer(|props| {
            rsx! {
                crate::components::PollCard { event: props.event }
            }
        });
        nostrblue_shared_ui::register_gif_picker_renderer(|props| {
            rsx! {
                crate::components::GifPicker {
                    on_gif_selected: props.on_gif_selected,
                    icon_only: props.icon_only,
                    aria_label: props.aria_label,
                    disabled: props.disabled,
                }
            }
        });
        nostrblue_shared_ui::register_poll_creator_modal_renderer(|props| {
            rsx! {
                crate::components::PollCreatorModal {
                    show: props.show,
                    on_poll_created: props.on_poll_created,
                }
            }
        });
        nostrblue_shared_ui::register_dinner_party_menu_section_renderer(|props| {
            rsx! {
                crate::routes::extras_split::DinnerPartyMenuSectionLazy {
                    event_coordinate: props.event_coordinate,
                    event_author: props.event_author,
                    event_kind: props.event_kind,
                    event_d_tag: props.event_d_tag,
                }
            }
        });
        #[cfg(feature = "weather")]
        nostrblue_shared_ui::register_weather_radar_controls_renderer(|props| {
            rsx! {
                crate::routes::weather::WeatherRadarControlsLazy {
                    handle: props.handle,
                    center: props.center,
                    server: props.server,
                }
            }
        });
        #[cfg(feature = "scripture")]
        nostrblue_shared_ui::register_verse_card_modal_renderer(|props| {
            rsx! {
                crate::routes::faith_split::VerseCardModalLazy {
                    verse_text: props.verse_text,
                    reference: props.reference,
                    initial_reflection: props.initial_reflection,
                    share_url: props.share_url,
                    is_quran: props.is_quran,
                    on_close: props.on_close,
                }
            }
        });
        #[cfg(feature = "scripture")]
        lifecycle::register_scripture_places_port(Arc::new(LazyScripturePlacesPort));
        nostrblue_shared_ui::register_entity_rating_summary_renderer(|props| {
            rsx! {
                crate::components::EntityRatingSummary {
                    mark: props.mark,
                    target: props.target,
                    target_title: props.target_title,
                    target_event_id: props.target_event_id,
                    target_kind: props.target_kind,
                    target_author_pubkey: props.target_author_pubkey,
                }
            }
        });
        nostrblue_shared_ui::register_entity_ratings_list_renderer(|props| {
            rsx! {
                crate::components::EntityRatingsList {
                    mark: props.mark,
                    target: props.target,
                }
            }
        });
        nostrblue_shared_ui::register_note_card_renderer(|props| {
            rsx! {
                crate::components::NoteCard {
                    event: props.event,
                    collapsible: props.collapsible,
                }
            }
        });

        lifecycle::register_playback_port(Arc::new(LazyPlaybackPort));
        #[cfg(feature = "native")]
        {
            // On native builds (Desktop / Android), register the audio downloads
            // runtime port and hydrate persisted download settings at startup so
            // `/maps` offline tile serving and Android Wi-Fi-only policy checks
            // work on cold boot before any audio route mounts. Kept strictly
            // under `#[cfg(feature = "native")]` so Web `main.wasm` remains
            // isolated from `nostrblue-audio`.
            nostrblue_audio::init();
            nostrblue_audio::stores::downloads::store::init_downloads();
        }
        nostrblue_shared_ui::register_mini_map_renderer(|props| {
            rsx! {
                crate::routes::events_places_split::MiniMapLazy {
                    point: props.point,
                    label: props.label,
                    query: props.query,
                }
            }
        });
        lifecycle::register_ai_nostr_tools_host_port(Arc::new(RootAiNostrToolsHostPort));
        lifecycle::register_dms_action_port(Arc::new(RootDmsActionPort));
        lifecycle::register_marmot_group_port(Arc::new(RootMarmotGroupPort));
        lifecycle::register_marmot_ui_port(Arc::new(RootMarmotUiPort));
        lifecycle::register_calendar_os_alert_hook(calendar_os_alert_hook);
        lifecycle::register_pinboard_query_port(Arc::new(RootPinboardQueryPort));
        #[cfg(feature = "marketplace")]
        lifecycle::register_shop_wallet_settlement_port(Arc::new(RootShopWalletSettlementPort));
        lifecycle::register_engagement_port(Arc::new(RootEngagementPort));

        lifecycle::register_terms_acceptance_resolver(|local_cached, blob_says, legacy_read| {
            Box::pin(async move {
                crate::stores::user_prefs::migration::resolve_terms_acceptance(
                    local_cached,
                    blob_says,
                    legacy_read,
                )
                .await
            })
        });

        #[cfg(feature = "mostro")]
        lifecycle::register_mostro_host_port(Arc::new(RootMostroHostPort));

        #[cfg(feature = "ai_chat")]
        lifecycle::register_ai_client_port(Arc::new(LazyAiClientPort));

        lifecycle::register_group_query_port(Arc::new(LazyGroupQueryPort));

        #[cfg(any(
            feature = "cashu",
            feature = "scruple",
            feature = "bch",
            feature = "btc",
            feature = "spark"
        ))]
        {
            nostrblue_wallets_ui::register_store_ports();
            nostrblue_shared_ui::register_clink_offer_renderer(|offer_bech32| {
                rsx! {
                    ClinkOfferCardLazy { offer_bech32 }
                }
            });
        }

        #[cfg(feature = "cashu")]
        {
            nostrblue_shared_ui::register_cashu_send_lightning_modal_renderer(|props| {
                rsx! {
                    crate::routes::wallets_split::CashuSendLightningModalLazy {
                        initial_invoice: props.initial_invoice,
                        on_close: props.on_close,
                    }
                }
            });
            nostrblue_shared_ui::register_cashu_token_renderer(|token| {
                rsx! {
                    crate::routes::wallets_split::CashuTokenCardLazy { token }
                }
            });
        }

        #[cfg(feature = "scruple")]
        nostrblue_shared_ui::register_scruplepay_checkout_modal_renderer(|props| {
            rsx! {
                crate::routes::wallets_split::ScruplePayCheckoutModalLazy {
                    open: props.open,
                    origin: props.origin,
                    invoice_id: props.invoice_id,
                    expected_grains: props.expected_grains,
                    on_close: props.on_close,
                    on_settled: props.on_settled,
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
        if let Some(port) = lifecycle::mostro_runtime_port() {
            port.unregister_monitors().await;
        }
    })
}

fn post_logout_async(
    outgoing_pubkey: Option<String>,
) -> lifecycle::LocalBoxFuture<'static, Result<(), String>> {
    Box::pin(async move {
        crate::stores::account_reset::reset_all_account_state_async(outgoing_pubkey.as_deref())
            .await;
        Ok(())
    })
}

fn login_start_sync() {
    crate::stores::user_prefs::migration::mark_post_login_started(
        crate::stores::auth_store::session_generation(),
    );
    crate::stores::user_prefs::migration::mark_load_scheduled();
    crate::stores::onboarding::init_for_active_account();
    crate::stores::notifications::load_checked_at();
}

fn login_settle(generation: u64) {
    let _guard = crate::stores::user_prefs::migration::SettleOnExit::new(generation);
}

fn login_post_relays(generation: u64) -> lifecycle::LocalBoxFuture<'static, ()> {
    Box::pin(async move {
        #[cfg(feature = "mostro")]
        {
            if crate::routes::mostro_split::has_local_mostro_state()
                || *lifecycle::MOSTRO_ACTIVATED.peek()
            {
                if lifecycle::mostro_runtime_port().is_none() {
                    let _ = crate::routes::mostro_split::ensure_mostro_loaded().await;
                    if !crate::stores::auth_store::session_current(generation) {
                        return;
                    }
                } else {
                    crate::routes::mostro_split::maybe_activate_mostro_from_local_state();
                }
            }
        }
        crate::stores::user_prefs::migration::load_preferences().await;
        #[cfg(not(any(
            feature = "cashu",
            feature = "scruple",
            feature = "bch",
            feature = "btc",
            feature = "spark",
            feature = "mostro"
        )))]
        let _ = generation;
        #[cfg(any(feature = "cashu", feature = "scruple", feature = "bch", feature = "btc", feature = "spark"))]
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
            if (crate::routes::mostro_split::has_local_mostro_state()
                || *lifecycle::MOSTRO_ACTIVATED.peek())
                && lifecycle::mostro_runtime_port().is_none()
            {
                let _ = crate::routes::mostro_split::ensure_mostro_loaded().await;
                if !crate::stores::auth_store::session_current(generation) {
                    return;
                }
            } else {
                crate::routes::mostro_split::maybe_activate_mostro_from_local_state();
            }
            if let Some(port) = lifecycle::mostro_runtime_port() {
                if matches!(
                    *crate::stores::user_prefs::MOSTRO_PREFS_LOAD_STATE.peek(),
                    crate::stores::ui::sidebar_store::Nip78LoadState::Pending
                        | crate::stores::ui::sidebar_store::Nip78LoadState::Loading
                ) {
                    port.load_and_migrate_prefs().await;
                    if !crate::stores::auth_store::session_current(generation) {
                        return;
                    }
                }
                port.on_login_post_lists(generation).await;
                if !crate::stores::auth_store::session_current(generation) {
                    return;
                }
            }
            crate::stores::user_prefs::migration::mark_post_login_mostro_handoff_done(generation);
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
    crate::routes::mostro_split::purge_account_storage_lightweight(pk);
    crate::stores::onboarding::purge_account_funds_storage(pk);
    crate::stores::social::marmot_store::reset_if_active(pk);
}

fn account_purge_async(pk: String) -> lifecycle::SendBoxFuture<'static, ()> {
    Box::pin(async move {
        crate::stores::social::marmot_store::purge_account_marmot_storage(&pk).await;
        #[cfg(feature = "scruple")]
        crate::stores::scruple::purge_account_blobs(&pk).await;
        #[cfg(feature = "bch")]
        crate::stores::bch::purge_account_blobs(&pk).await;
        #[cfg(feature = "spark")]
        crate::stores::spark::purge_account_blobs(&pk).await;
    })
}

fn memory_trim(level: TrimLevel) {
    crate::stores::ui::search_results_cache::invalidate_all();
    match level {
        TrimLevel::Moderate => {
            crate::components::rich_content::trim_rich_content_cache(128);
            #[cfg(feature = "cashu")]
            nostrblue_wallets_ui::stores::cashu::nutzap_signals::trim_nutzap_info_cache(500);
            #[cfg(feature = "scruple")]
            nostrblue_wallets_ui::stores::scruple::trim_tip_config_cache(500);
            #[cfg(feature = "bch")]
            nostrblue_wallets_ui::stores::bch::trim_address_cache(500);
            #[cfg(any(
                feature = "cashu",
                feature = "scruple",
                feature = "bch",
                feature = "btc",
                feature = "spark"
            ))]
            nostrblue_core::stores::clink_store::trim_nip05_offer_cache(128);
        }
        TrimLevel::Critical => {
            crate::components::rich_content::trim_rich_content_cache(0);
            #[cfg(feature = "cashu")]
            nostrblue_wallets_ui::stores::cashu::nutzap_signals::trim_nutzap_info_cache(0);
            #[cfg(feature = "scruple")]
            nostrblue_wallets_ui::stores::scruple::trim_tip_config_cache(0);
            #[cfg(feature = "bch")]
            nostrblue_wallets_ui::stores::bch::trim_address_cache(0);
            #[cfg(any(
                feature = "cashu",
                feature = "scruple",
                feature = "bch",
                feature = "btc",
                feature = "spark"
            ))]
            nostrblue_core::stores::clink_store::trim_nip05_offer_cache(0);
        }
    }
    lifecycle::run_vertical_trim_hooks(level);
    if matches!(level, TrimLevel::Critical) {
        crate::services::aggregation::clear_interaction_counts_cache();
    }
}

fn proxy_change() -> lifecycle::LocalBoxFuture<'static, ()> {
    Box::pin(async {
        if crate::platform::http::is_full_proxy_active() {
            crate::stores::call_store::disconnect_for_full_proxy_if_active().await;
        }
        #[cfg(all(feature = "cashu", not(target_arch = "wasm32")))]
        if let Err(e) = crate::stores::cashu_cdk_bridge::reapply_proxy().await {
            log::warn!("Failed to apply updated proxy to Cashu wallet repository: {e}");
        }
        #[cfg(all(feature = "spark", not(target_arch = "wasm32")))]
        if let Err(e) = crate::stores::spark::reapply_proxy().await {
            log::warn!("Failed to apply updated proxy to Spark wallet transport: {e}");
        }
        #[cfg(feature = "bch_native")]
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

struct LazyPlaybackPort;

fn dispatch_after_audio_load(action: impl FnOnce(&dyn lifecycle::PlaybackCommandPort) + 'static) {
    crate::platform::spawn::spawn_forever_catch_unwind("lazy_audio_playback", async move {
        if crate::routes::audio_split::ensure_audio_loaded().await
            && let Some(port) = lifecycle::playback_port()
        {
            action(port.as_ref());
        }
    });
}

impl lifecycle::PlaybackCommandPort for LazyPlaybackPort {
    fn play_track(&self, req: lifecycle::AudioTrackRequest) {
        dispatch_after_audio_load(move |port| port.play_track(req));
    }

    fn play_track_at(
        &self,
        req: lifecycle::AudioTrackRequest,
        queue: Option<Vec<lifecycle::AudioTrackRequest>>,
        start_index: Option<usize>,
        start_secs: f64,
    ) {
        dispatch_after_audio_load(move |port| {
            port.play_track_at(req, queue, start_index, start_secs);
        });
    }

    fn play_or_toggle(
        &self,
        req: lifecycle::AudioTrackRequest,
        queue: Option<Vec<lifecycle::AudioTrackRequest>>,
        start_index: Option<usize>,
    ) {
        dispatch_after_audio_load(move |port| port.play_or_toggle(req, queue, start_index));
    }

    fn play_track_with_queue(
        &self,
        req: lifecycle::AudioTrackRequest,
        queue: Option<Vec<lifecycle::AudioTrackRequest>>,
        start_index: Option<usize>,
    ) {
        dispatch_after_audio_load(move |port| {
            port.play_track_with_queue(req, queue, start_index);
        });
    }

    fn append_to_queue(&self, tracks: Vec<lifecycle::AudioTrackRequest>) {
        dispatch_after_audio_load(move |port| port.append_to_queue(tracks));
    }

    fn set_active_markers(&self, track_id: String, markers: Vec<lifecycle::PlaybackMarker>) {
        dispatch_after_audio_load(move |port| port.set_active_markers(track_id, markers));
    }

    fn set_stop_at_end(&self, stop_at_end: bool) {
        dispatch_after_audio_load(move |port| port.set_stop_at_end(stop_at_end));
    }

    fn pause(&self) {
        // Audio chunk has not loaded yet, so nothing is playing.
    }

    fn toggle_play_pause(&self) {}

    fn seek_to(&self, _position_secs: f64) {}

    fn is_playing_id(&self, _id: &str) -> bool {
        false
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

    fn send_dm(
        &self,
        recipient_pubkey: String,
        content: String,
    ) -> lifecycle::LocalBoxFuture<'static, Result<String, String>> {
        Box::pin(async move {
            let res = crate::stores::social::dms::send_dm(recipient_pubkey, content).await?;
            Ok(res.event_id)
        })
    }
}

struct RootMarmotGroupPort;

impl lifecycle::MarmotGroupPort for RootMarmotGroupPort {
    fn list_groups_reactive(&self) -> Vec<lifecycle::MarmotGroupSummary> {
        crate::stores::social::marmot_store::MARMOT_GROUPS
            .read()
            .iter()
            .filter(|g| {
                !g.is_device_group
                    && !g.is_removed
                    && !g.pending_confirmation
                    && g.lifecycle != nostrblue_protocol::marmot_types::GroupLifecycle::Disbanded
            })
            .map(|g| lifecycle::MarmotGroupSummary {
                mls_group_id_hex: g.mls_group_id_hex.clone(),
                name: g.name.clone(),
                member_count: g.members.len(),
            })
            .collect()
    }

    fn group_messages_tracked(
        &self,
        mls_group_id_hex: &str,
    ) -> Vec<lifecycle::MarmotAppEventSummary> {
        let now = crate::platform::timestamp::now_secs();
        crate::stores::social::marmot_store::get_group_messages_tracked(mls_group_id_hex)
            .into_iter()
            .filter(|m| !m.invalidated && !m.expires_at.is_some_and(|exp| exp <= now))
            .map(|m| lifecycle::MarmotAppEventSummary {
                event_id: m.event_id,
                sender_pubkey_hex: m.sender_pubkey_hex,
                kind: m.kind,
                created_at: m.created_at,
                content: m.content,
                tags: m.tags,
            })
            .collect()
    }

    fn send_text_message(
        &self,
        mls_group_id_hex: String,
        body: String,
    ) -> lifecycle::LocalBoxFuture<'static, Result<String, String>> {
        run_unmount_safe("marmot_port_send_text", async move {
            let msg =
                crate::stores::social::marmot_store::send_message(&mls_group_id_hex, &body).await?;
            Ok(msg.event_id)
        })
    }

    fn send_app_event(
        &self,
        mls_group_id_hex: String,
        kind: u16,
        content: String,
        tags: Vec<Vec<String>>,
    ) -> lifecycle::LocalBoxFuture<'static, Result<String, String>> {
        run_unmount_safe("marmot_port_send_app", async move {
            let msg = crate::stores::social::marmot_store::send_app_event(
                &mls_group_id_hex,
                kind,
                &content,
                tags,
            )
            .await?;
            Ok(msg.event_id)
        })
    }
}

/// Run a non-idempotent Marmot MLS / Blossom mutation on Dioxus's root scope so
/// component unmount or route navigation never cancels an in-flight MLS commit,
/// Welcome delivery, or Blossom upload mid-flight (Dioxus 0.7 component `spawn`
/// drops futures on scope teardown).
fn run_unmount_safe<T, F>(
    name: &'static str,
    fut: F,
) -> lifecycle::LocalBoxFuture<'static, Result<T, String>>
where
    T: 'static,
    F: std::future::Future<Output = Result<T, String>> + 'static,
{
    let (tx, rx) = futures::channel::oneshot::channel();
    crate::platform::spawn::spawn_forever_catch_unwind(name, async move {
        let res = fut.await;
        let _ = tx.send(res);
    });
    Box::pin(async move {
        rx.await
            .unwrap_or_else(|_| Err("Marmot task terminated unexpectedly".to_string()))
    })
}

struct RootMarmotUiPort;

impl lifecycle::MarmotUiPort for RootMarmotUiPort {
    fn ensure_initialized(&self) -> lifecycle::LocalBoxFuture<'static, Result<(), String>> {
        Box::pin(async { crate::stores::social::marmot_store::ensure_initialized_async().await })
    }

    fn publish_own_key_package(&self) -> lifecycle::LocalBoxFuture<'static, Result<String, String>> {
        run_unmount_safe("marmot_ui_publish_kp", async {
            crate::stores::social::marmot_store::ensure_key_package_published().await
        })
    }

    fn rotate_key_package(&self) -> lifecycle::LocalBoxFuture<'static, Result<String, String>> {
        run_unmount_safe("marmot_ui_rotate_kp", async {
            crate::stores::social::marmot_store::rotate_key_package().await
        })
    }

    fn sync_welcomes_and_messages(
        &self,
    ) -> lifecycle::LocalBoxFuture<'static, Result<usize, String>> {
        Box::pin(async { crate::stores::social::marmot_store::sync_welcomes_and_messages().await })
    }

    fn fetch_peer_kp_status(
        &self,
        pubkey_hex: String,
    ) -> lifecycle::LocalBoxFuture<'static, Result<lifecycle::MarmotPeerKpStatus, String>> {
        Box::pin(async move {
            crate::stores::social::marmot_store::fetch_peer_kp_status(&pubkey_hex).await
        })
    }

    fn create_group(
        &self,
        name: String,
        description: String,
        member_pubkeys: Vec<String>,
        relays: Vec<String>,
        disappearing_secs: Option<u64>,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::MarmotGroupSummary, String>,
    > {
        run_unmount_safe("marmot_ui_create_group", async move {
            crate::stores::social::marmot_store::create_group_with_options(
                name,
                description,
                relays,
                Vec::new(),
                member_pubkeys,
                None,
                disappearing_secs,
            )
            .await
        })
    }

    fn accept_welcome(
        &self,
        wrap_event_id: String,
        allow_untrusted_hosts: bool,
    ) -> lifecycle::LocalBoxFuture<'static, Result<lifecycle::MarmotAcceptWelcomeOutcome, String>>
    {
        run_unmount_safe("marmot_ui_accept_welcome", async move {
            crate::stores::social::marmot_store::accept_welcome_with_consent(
                &wrap_event_id,
                allow_untrusted_hosts,
            )
            .await
        })
    }

    fn dismiss_welcome(
        &self,
        wrap_event_id: String,
    ) -> lifecycle::LocalBoxFuture<'static, Result<(), String>> {
        Box::pin(async move {
            crate::stores::social::marmot_store::dismiss_welcome(&wrap_event_id);
            Ok(())
        })
    }

    fn accept_pending_group_invitation(
        &self,
        group_id: String,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::MarmotGroupSummary, String>,
    > {
        run_unmount_safe("marmot_ui_accept_pending_group", async move {
            crate::stores::social::marmot_store::accept_pending_group_invitation(&group_id).await
        })
    }

    fn decline_pending_group_invitation(
        &self,
        group_id: String,
        confirm_admin_step_down: bool,
    ) -> lifecycle::LocalBoxFuture<'static, Result<lifecycle::MarmotDeclineInviteOutcome, String>>
    {
        run_unmount_safe("marmot_ui_decline_pending_group", async move {
            crate::stores::social::marmot_store::decline_pending_group_invitation_with_options(
                &group_id,
                confirm_admin_step_down,
            )
            .await
        })
    }

    fn decline_pending_group_invitation_local(
        &self,
        group_id: String,
    ) -> lifecycle::LocalBoxFuture<'static, Result<(), String>> {
        run_unmount_safe("marmot_ui_decline_pending_group_local", async move {
            crate::stores::social::marmot_store::decline_pending_group_invitation_local(&group_id)
                .await
        })
    }

    fn add_members(
        &self,
        group_id: String,
        member_pubkeys: Vec<String>,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::MarmotGroupSummary, String>,
    > {
        run_unmount_safe("marmot_ui_add_members", async move {
            for pk in member_pubkeys {
                let trimmed = pk.trim();
                if !trimmed.is_empty() {
                    crate::stores::social::marmot_store::invite_member(&group_id, trimmed).await?;
                }
            }
            crate::stores::social::marmot_store::MARMOT_GROUPS
                .peek()
                .iter()
                .find(|g| g.mls_group_id_hex == group_id)
                .cloned()
                .ok_or_else(|| "MLS group summary unavailable after adding members".to_string())
        })
    }

    fn remove_member(
        &self,
        group_id: String,
        member_pubkey: String,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::MarmotGroupSummary, String>,
    > {
        run_unmount_safe("marmot_ui_remove_member", async move {
            crate::stores::social::marmot_store::remove_member(&group_id, &member_pubkey).await
        })
    }

    fn update_group_metadata(
        &self,
        group_id: String,
        name: Option<String>,
        description: Option<String>,
        relays: Option<Vec<String>>,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::MarmotGroupSummary, String>,
    > {
        run_unmount_safe("marmot_ui_update_metadata", async move {
            crate::stores::social::marmot_store::update_group_metadata(
                &group_id,
                name,
                description,
                relays,
                None,
                false,
            )
            .await
        })
    }

    fn set_admin_pubkeys(
        &self,
        group_id: String,
        admin_pubkeys: Vec<String>,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::MarmotGroupSummary, String>,
    > {
        run_unmount_safe("marmot_ui_set_admins", async move {
            crate::stores::social::marmot_store::update_group_metadata(
                &group_id,
                None,
                None,
                None,
                Some(admin_pubkeys),
                false,
            )
            .await
        })
    }

    fn set_disappearing_timer(
        &self,
        group_id: String,
        retention_secs: u64,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::MarmotGroupSummary, String>,
    > {
        run_unmount_safe("marmot_ui_set_timer", async move {
            crate::stores::social::marmot_store::update_group_settings(
                &group_id,
                None,
                None,
                None,
                None,
                Some(retention_secs),
                None,
                None,
                None,
                None,
                false,
            )
            .await
        })
    }

    fn rotate_group_keys(
        &self,
        group_id: String,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::MarmotGroupSummary, String>,
    > {
        run_unmount_safe("marmot_ui_rotate_keys", async move {
            let _ = crate::stores::social::marmot_store::rotate_group_keys(&group_id).await?;
            crate::stores::social::marmot_store::MARMOT_GROUPS
                .peek()
                .iter()
                .find(|g| g.mls_group_id_hex == group_id)
                .cloned()
                .ok_or_else(|| "MLS group summary unavailable after key rotation".to_string())
        })
    }

    fn upgrade_group_capabilities(
        &self,
        group_id: String,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::MarmotGroupSummary, String>,
    > {
        run_unmount_safe("marmot_ui_upgrade_caps", async move {
            crate::stores::social::marmot_store::upgrade_group_capabilities(&group_id).await
        })
    }

    fn get_reinit_readiness(
        &self,
        group_id: String,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::MarmotReinitReadiness, String>,
    > {
        Box::pin(async move {
            crate::stores::social::marmot_store::get_reinit_readiness(&group_id).await
        })
    }

    fn request_reinit_key_packages(
        &self,
        group_id: String,
    ) -> lifecycle::LocalBoxFuture<'static, Result<(), String>> {
        run_unmount_safe("marmot_ui_req_reinit_kps", async move {
            crate::stores::social::marmot_store::request_reinit_key_packages(&group_id).await
        })
    }

    fn upgrade_group_to_post_quantum(
        &self,
        group_id: String,
    ) -> lifecycle::LocalBoxFuture<'static, Result<String, String>> {
        run_unmount_safe("marmot_ui_upgrade_pq", async move {
            crate::stores::social::marmot_store::upgrade_group_to_post_quantum(&group_id).await
        })
    }

    fn sync_own_devices_into_chat(
        &self,
        group_id: String,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::MarmotGroupSummary, String>,
    > {
        run_unmount_safe("marmot_ui_sync_devices", async move {
            crate::stores::social::marmot_store::sync_own_devices_into_chat(&group_id).await
        })
    }

    fn retry_group_hydration(
        &self,
        group_id: String,
    ) -> lifecycle::LocalBoxFuture<'static, Result<(), String>> {
        run_unmount_safe("marmot_ui_retry_hydration", async move {
            crate::stores::social::marmot_store::retry_group_hydration(&group_id).await
        })
    }

    fn dismiss_group_alert(&self, group_id: &str, index: usize) {
        crate::stores::social::marmot_store::dismiss_group_alert(group_id, index);
    }

    fn retry_pending_send(
        &self,
        group_id: String,
        send_id: String,
    ) -> lifecycle::LocalBoxFuture<'static, Result<(), String>> {
        run_unmount_safe("marmot_ui_retry_send", async move {
            crate::stores::social::marmot_store::retry_pending_send(&group_id, &send_id).await
        })
    }

    fn discard_pending_send(&self, group_id: &str, send_id: &str) {
        crate::stores::social::marmot_store::discard_pending_send(group_id, send_id);
    }

    fn leave_group(&self, group_id: String) -> lifecycle::LocalBoxFuture<'static, Result<(), String>> {
        run_unmount_safe("marmot_ui_leave_group", async move {
            crate::stores::social::marmot_store::leave_group(&group_id).await
        })
    }

    fn disband_group(
        &self,
        group_id: String,
    ) -> lifecycle::LocalBoxFuture<'static, Result<(), String>> {
        run_unmount_safe("marmot_ui_disband_group", async move {
            crate::stores::social::marmot_store::update_group_metadata(
                &group_id, None, None, None, None, true,
            )
            .await
            .map(|_| ())
        })
    }

    fn delete_solo_group(
        &self,
        group_id: String,
    ) -> lifecycle::LocalBoxFuture<'static, Result<(), String>> {
        run_unmount_safe("marmot_ui_delete_solo", async move {
            crate::stores::social::marmot_store::reset_group_local_state(&group_id).await
        })
    }

    fn send_group_message(
        &self,
        group_id: String,
        content: String,
        reply_to: Option<String>,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::DecryptedMarmotMessage, String>,
    > {
        run_unmount_safe("marmot_ui_send_msg", async move {
            let trimmed = content.trim();
            if trimmed.is_empty() {
                return Err("Message cannot be empty".to_string());
            }
            if let Some(tid) = reply_to.filter(|s| !s.trim().is_empty()) {
                crate::stores::social::marmot_store::send_app_event(
                    &group_id,
                    nostrblue_protocol::marmot_types::KIND_INNER_CHAT_RUMOR,
                    trimmed,
                    vec![vec!["e".to_string(), tid]],
                )
                .await
            } else {
                crate::stores::social::marmot_store::send_message(&group_id, trimmed).await
            }
        })
    }

    fn send_group_rumor(
        &self,
        group_id: String,
        kind: u16,
        content: String,
        tags: Vec<Vec<String>>,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::DecryptedMarmotMessage, String>,
    > {
        run_unmount_safe("marmot_ui_send_rumor", async move {
            crate::stores::social::marmot_store::send_app_event(&group_id, kind, &content, tags)
                .await
        })
    }

    fn send_group_reaction(
        &self,
        group_id: String,
        target_id: String,
        emoji: String,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::DecryptedMarmotMessage, String>,
    > {
        run_unmount_safe("marmot_ui_send_reaction", async move {
            crate::stores::social::marmot_store::send_app_event(
                &group_id,
                nostrblue_protocol::marmot_types::KIND_INNER_REACTION,
                &emoji,
                vec![vec!["e".to_string(), target_id]],
            )
            .await
        })
    }

    fn send_group_custom_reaction(
        &self,
        group_id: String,
        target_id: String,
        shortcode: String,
        emoji_url: String,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::DecryptedMarmotMessage, String>,
    > {
        run_unmount_safe("marmot_ui_send_custom_reaction", async move {
            crate::stores::social::marmot_store::send_group_custom_reaction(
                &group_id,
                &target_id,
                &shortcode,
                &emoji_url,
            )
            .await
        })
    }

    fn send_group_message_edit(
        &self,
        group_id: String,
        target_id: String,
        new_content: String,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::DecryptedMarmotMessage, String>,
    > {
        run_unmount_safe("marmot_ui_send_edit", async move {
            crate::stores::social::marmot_store::send_app_event(
                &group_id,
                nostrblue_protocol::marmot_types::KIND_INNER_EDIT,
                &new_content,
                vec![vec!["e".to_string(), target_id]],
            )
            .await
        })
    }

    fn send_group_message_delete(
        &self,
        group_id: String,
        target_id: String,
        reason: Option<String>,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::DecryptedMarmotMessage, String>,
    > {
        run_unmount_safe("marmot_ui_send_delete", async move {
            crate::stores::social::marmot_store::send_app_event(
                &group_id,
                nostrblue_protocol::marmot_types::KIND_INNER_DELETE,
                reason.as_deref().unwrap_or(""),
                vec![vec!["e".to_string(), target_id]],
            )
            .await
        })
    }

    fn delete_group_message_local(
        &self,
        group_id: String,
        target_id: String,
    ) -> lifecycle::LocalBoxFuture<'static, Result<(), String>> {
        run_unmount_safe("marmot_ui_delete_local", async move {
            crate::stores::social::marmot_store::delete_group_message_local(&group_id, &target_id)
                .await
        })
    }

    fn load_older_group_messages(
        &self,
        group_id: String,
    ) -> lifecycle::LocalBoxFuture<'static, Result<usize, String>> {
        run_unmount_safe("marmot_ui_load_older", async move {
            crate::stores::social::marmot_store::load_older_group_messages(&group_id).await
        })
    }

    fn send_group_media(
        &self,
        group_id: String,
        bytes: Vec<u8>,
        mime_type: String,
        filename: String,
        caption: String,
        reply_to: Option<String>,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::DecryptedMarmotMessage, String>,
    > {
        run_unmount_safe("marmot_ui_send_media", async move {
            crate::stores::social::marmot_store::send_group_media(
                &group_id, bytes, filename, mime_type, caption, reply_to,
            )
            .await
        })
    }

    fn fetch_and_decrypt_group_media(
        &self,
        group_id: String,
        attachment: nostrblue_protocol::marmot_media::MarmotMediaAttachment,
    ) -> lifecycle::LocalBoxFuture<'static, Result<Vec<u8>, String>> {
        Box::pin(async move {
            crate::stores::social::marmot_store::fetch_and_decrypt_group_media_bytes(
                &group_id,
                &attachment,
            )
            .await
        })
    }

    fn upload_and_set_group_avatar(
        &self,
        group_id: String,
        bytes: Vec<u8>,
        mime_type: String,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::MarmotGroupSummary, String>,
    > {
        run_unmount_safe("marmot_ui_set_avatar", async move {
            crate::stores::social::marmot_store::upload_and_set_group_avatar(
                &group_id, bytes, mime_type,
            )
            .await
        })
    }

    fn clear_group_avatar(
        &self,
        group_id: String,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::MarmotGroupSummary, String>,
    > {
        run_unmount_safe("marmot_ui_clear_avatar", async move {
            crate::stores::social::marmot_store::clear_group_avatar(&group_id).await
        })
    }

    fn fetch_and_decrypt_group_avatar(
        &self,
        group_id: String,
    ) -> lifecycle::LocalBoxFuture<'static, Result<Option<lifecycle::DecryptedGroupAvatar>, String>> {
        Box::pin(async move {
            crate::stores::social::marmot_store::fetch_and_decrypt_group_avatar_bytes(&group_id)
                .await
        })
    }

    fn get_group_diagnostics(
        &self,
        group_id: String,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::MarmotDiagnosticsSnapshot, String>,
    > {
        Box::pin(async move {
            crate::stores::social::marmot_store::get_group_diagnostics(&group_id).await
        })
    }

    fn check_own_key_package_health(
        &self,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::MarmotOwnedKeyPackageHealth, String>,
    > {
        Box::pin(async {
            crate::stores::social::marmot_store::check_own_key_package_health().await
        })
    }

    fn list_linked_devices(
        &self,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<Vec<nostrblue_protocol::marmot_types::MarmotLinkedDeviceInfo>, String>,
    > {
        Box::pin(async {
            crate::stores::social::marmot_store::list_linked_devices().await
        })
    }

    fn update_linked_device_entry(
        &self,
        device_group_id: String,
        slot_id: String,
        label: String,
        add_to_all_chats: bool,
        bring_history: bool,
        keep_while_inactive: bool,
    ) -> lifecycle::LocalBoxFuture<'static, Result<(), String>> {
        run_unmount_safe("marmot_ui_update_device", async move {
            crate::stores::social::marmot_store::update_linked_device_entry(
                &device_group_id,
                &slot_id,
                label,
                add_to_all_chats,
                bring_history,
                keep_while_inactive,
            )
            .await
        })
    }

    fn unlink_device(
        &self,
        device_group_id: String,
        slot_id: String,
    ) -> lifecycle::LocalBoxFuture<'static, Result<(), String>> {
        run_unmount_safe("marmot_ui_unlink_device", async move {
            crate::stores::social::marmot_store::unlink_device(&device_group_id, &slot_id).await
        })
    }

    fn list_peer_pq_key_alerts(
        &self,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<Vec<nostrblue_protocol::marmot_types::MarmotPeerPqKeyAlert>, String>,
    > {
        Box::pin(async {
            crate::stores::social::marmot_store::list_peer_pq_key_alerts().await
        })
    }

    fn confirm_peer_pq_key(
        &self,
        account_id_hex: String,
        observed_pq_key_hash_hex: Option<String>,
    ) -> lifecycle::LocalBoxFuture<'static, Result<(), String>> {
        run_unmount_safe("marmot_ui_confirm_pq_key", async move {
            crate::stores::social::marmot_store::confirm_peer_pq_key(
                &account_id_hex,
                observed_pq_key_hash_hex,
            )
            .await
        })
    }

    fn dismiss_peer_pq_key_alert(
        &self,
        account_id_hex: String,
        observed_pq_key_hash_hex: Option<String>,
    ) -> lifecycle::LocalBoxFuture<'static, Result<(), String>> {
        run_unmount_safe("marmot_ui_dismiss_pq_alert", async move {
            crate::stores::social::marmot_store::dismiss_peer_pq_key_alert(
                &account_id_hex,
                observed_pq_key_hash_hex,
            )
            .await
        })
    }

    fn group_relay_health(
        &self,
        relays: &[String],
    ) -> Vec<nostrblue_protocol::marmot_types::MarmotRelayHealthStatus> {
        let health = crate::stores::relay::health::RELAY_HEALTH.read();
        relays
            .iter()
            .map(|raw_url| {
                let normalized = raw_url.trim().trim_end_matches('/');
                let entry = health
                    .relays
                    .get(raw_url)
                    .or_else(|| health.relays.get(normalized))
                    .or_else(|| health.relays.get(&format!("{normalized}/")))
                    .or_else(|| {
                        let canonical = crate::stores::nostr_client::resolve_effective_relay_urls(
                            std::slice::from_ref(raw_url),
                        );
                        canonical.first().and_then(|c| {
                            let c_str = c.as_str();
                            let c_trim = c_str.trim_end_matches('/');
                            health
                                .relays
                                .get(c_str)
                                .or_else(|| health.relays.get(c_trim))
                                .or_else(|| health.relays.get(&format!("{c_trim}/")))
                        })
                    });
                match entry {
                    Some(e) => nostrblue_protocol::marmot_types::MarmotRelayHealthStatus {
                        url: raw_url.clone(),
                        connected: e.connected,
                        consecutive_failures: e.consecutive_failures,
                        quarantine_count: e.quarantine_count,
                    },
                    None => nostrblue_protocol::marmot_types::MarmotRelayHealthStatus {
                        url: raw_url.clone(),
                        connected: false,
                        consecutive_failures: 0,
                        quarantine_count: 0,
                    },
                }
            })
            .collect()
    }

    fn pairing_start_new_device(
        &self,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<Option<nostrblue_protocol::marmot_types::MarmotPairingStatus>, String>,
    > {
        run_unmount_safe("marmot_ui_pairing_start", async {
            crate::stores::social::marmot_store::pairing_start_new_device_flow().await
        })
    }

    fn pairing_answer_existing_device(
        &self,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<Option<nostrblue_protocol::marmot_types::MarmotPairingStatus>, String>,
    > {
        run_unmount_safe("marmot_ui_pairing_answer", async {
            crate::stores::social::marmot_store::pairing_answer_existing_device_flow().await
        })
    }

    fn pairing_confirm_sas(
        &self,
        device_group_id_hex: Option<String>,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<Option<nostrblue_protocol::marmot_types::MarmotPairingStatus>, String>,
    > {
        run_unmount_safe("marmot_ui_pairing_confirm", async move {
            crate::stores::social::marmot_store::pairing_confirm_sas_flow(device_group_id_hex).await
        })
    }

    fn pairing_cancel(&self) -> lifecycle::LocalBoxFuture<'static, Result<(), String>> {
        run_unmount_safe("marmot_ui_pairing_cancel", async {
            let (_, outbound_kind, outbound_content) =
                crate::stores::social::marmot_store::pairing_cancel().await?;
            if let (Some(kind), Some(content)) = (outbound_kind, outbound_content) {
                let _ = crate::stores::social::marmot_store::publish_pairing_message_to_self(
                    kind, content,
                )
                .await;
            }
            Ok(())
        })
    }

    fn mark_group_read(&self, group_id: &str) {
        crate::stores::dms::mark_mls_group_read(group_id);
    }

    fn mark_all_groups_read(&self) {
        let gids: Vec<String> = crate::stores::social::marmot_store::MARMOT_GROUPS
            .peek()
            .iter()
            .filter(|g| !g.is_device_group && !g.pending_confirmation)
            .map(|g| g.mls_group_id_hex.clone())
            .collect();
        for gid in gids {
            crate::stores::dms::mark_mls_group_read(&gid);
        }
    }

    fn group_unread_count(&self, group_id: &str) -> u32 {
        crate::stores::dms::mls_group_unread_count(group_id) as u32
    }

    fn room_notification_mode(
        &self,
        room_key: &str,
    ) -> nostrblue_protocol::messaging_types::ChatNotificationMode {
        crate::stores::dms::room_notification_mode(room_key)
    }

    fn set_room_notification_mode(
        &self,
        room_key: &str,
        mode: nostrblue_protocol::messaging_types::ChatNotificationMode,
    ) {
        crate::stores::dms::set_room_notification_mode(room_key, mode);
    }

    fn is_room_pinned(&self, room_key: &str) -> bool {
        crate::stores::dms::is_room_pinned(room_key)
    }

    fn toggle_pin_room(&self, room_key: &str) {
        crate::stores::dms::toggle_pin_room(room_key);
    }

    fn is_room_archived(&self, room_key: &str) -> bool {
        crate::stores::dms::is_room_archived(room_key)
    }

    fn toggle_archive_room(&self, room_key: &str) {
        crate::stores::dms::toggle_archive_room(room_key);
    }

    fn get_draft_peek(&self, room_key: &str) -> String {
        crate::stores::dms::get_dm_draft_peek(room_key)
    }

    fn set_draft(&self, room_key: &str, text: String) {
        crate::stores::dms::set_dm_draft(room_key, text);
    }

    fn default_disappearing_secs(&self) -> u64 {
        crate::stores::dms::marmot_default_disappearing_secs()
    }

    fn link_previews_enabled(&self) -> bool {
        crate::stores::dms::marmot_link_previews_enabled()
    }

    fn auto_decrypt_known_media(&self) -> bool {
        crate::stores::dms::auto_decrypt_known_media_enabled()
    }
}

fn calendar_os_alert_hook(
    dedup_key: &str,
    now_secs: u64,
    title: &str,
    body: &str,
    target_path: &str,
) {
    crate::stores::ui::notifications::dispatch_category_os_alert(
        nostrblue_protocol::notification_policy::AlertCategory::Calendar,
        crate::platform::os_notify::NotifyKind::Calendar,
        dedup_key,
        None,
        Some(dedup_key),
        now_secs,
        None,
        title,
        body,
        Some(target_path),
        true,
        true,
        false,
    );
}

struct RootPinboardQueryPort;

impl lifecycle::PinboardQueryPort for RootPinboardQueryPort {
    fn fetch_pinboards_by_domain(
        &self,
        domain: nostrblue_protocol::pinboards::BoardDomainId,
        limit: usize,
    ) -> lifecycle::LocalBoxFuture<'static, Result<Vec<lifecycle::PinboardSummary>, String>> {
        Box::pin(async move {
            let boards =
                crate::stores::pin_boards_store::fetch_pinboards_by_domain(domain, limit).await?;
            Ok(boards
                .into_iter()
                .map(|b| lifecycle::PinboardSummary {
                    title: b.display_title().to_string(),
                    a_tag: b.a_tag,
                    naddr: b.naddr,
                    description: b.description,
                    image: b.image,
                    collaborative: b.collaborative,
                    tags: b.tags,
                })
                .collect())
        })
    }
}

/// Drop guard that clears a static `AtomicBool` loading flag even if the
/// owning future is cancelled or panics across an `.await` point.
struct ResetOnDrop(&'static std::sync::atomic::AtomicBool);

impl Drop for ResetOnDrop {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

#[cfg(feature = "scripture")]
struct LazyScripturePlacesPort;

#[cfg(feature = "scripture")]
impl lifecycle::ScripturePlacesPort for LazyScripturePlacesPort {
    fn load_chapter_places(
        &self,
        book: String,
        chapter: u32,
    ) -> lifecycle::LocalBoxFuture<'static, Result<Vec<lifecycle::ScripturePlaceSummary>, String>>
    {
        Box::pin(async move {
            static LOADING_GUARD: std::sync::atomic::AtomicBool =
                std::sync::atomic::AtomicBool::new(false);
            if LOADING_GUARD.swap(true, std::sync::atomic::Ordering::SeqCst) {
                return Err("Scripture places port is still initializing".to_string());
            }
            let _reset = ResetOnDrop(&LOADING_GUARD);
            let loaded = crate::routes::faith_split::ensure_faith_loaded().await;
            drop(_reset);
            if !loaded {
                return Err("Failed to load Faith & Scripture module".to_string());
            }
            // `nostrblue_faith::init()` replaced this lazy port with the real implementation.
            let Some(port) = lifecycle::scripture_places_port() else {
                return Err("Scripture places port unavailable".to_string());
            };
            port.load_chapter_places(book, chapter).await
        })
    }
}

#[cfg(feature = "ai_chat")]
struct LazyAiClientPort;

#[cfg(feature = "ai_chat")]
fn ai_credentials_value_is_configured(val: &serde_json::Value) -> bool {
    let has_nonempty_str = |v: Option<&serde_json::Value>| {
        v.and_then(|x| x.as_str())
            .is_some_and(|s| !s.trim().is_empty())
    };
    let has_ppq = has_nonempty_str(val.get("ppq_api_key"))
        || val.get("ppq_account").is_some_and(|acct| {
            has_nonempty_str(acct.get("api_key"))
                || has_nonempty_str(acct.get("managed_api_key"))
        });
    let has_routstr = has_nonempty_str(val.get("routstr_api_key"));
    let has_custom = val
        .get("custom_providers")
        .and_then(|v| v.as_array())
        .is_some_and(|arr| {
            arr.iter()
                .any(|p| has_nonempty_str(p.get("api_key")) && has_nonempty_str(p.get("base_url")))
        });
    has_ppq || has_routstr || has_custom
}

#[cfg(feature = "ai_chat")]
impl lifecycle::AiClientPort for LazyAiClientPort {
    fn is_configured(&self) -> bool {
        // Lightweight presence check against pending vertical prefs and
        // local/secure cache without statically linking `nostrblue-ai-chat`
        // into `main.wasm`.
        if let Some(pending_val) = lifecycle::snapshot_vertical_prefs_json("ai_credentials")
            && ai_credentials_value_is_configured(&pending_val)
        {
            return true;
        }
        let scoped_key = crate::stores::auth_store::get_pubkey()
            .map(|pk| pk.trim().to_ascii_lowercase())
            .filter(|pk| !pk.is_empty())
            .map(|pk| format!("nostr_blue_ai_provider_state_{pk}"))
            .unwrap_or_else(|| "nostr_blue_ai_provider_state_anonymous".to_string());
        let json = match crate::platform::secure_storage::lookup_secret(&scoped_key) {
            crate::platform::secure_storage::SecretLookup::Found(secret) => secret,
            crate::platform::secure_storage::SecretLookup::NotFound
            | crate::platform::secure_storage::SecretLookup::Error(_) => return false,
        };
        let Ok(val) = serde_json::from_str::<serde_json::Value>(&json) else {
            return false;
        };
        ai_credentials_value_is_configured(&val)
    }

    fn complete(
        &self,
        req: lifecycle::AiPromptRequest,
    ) -> lifecycle::LocalBoxFuture<'static, Result<String, String>> {
        Box::pin(async move {
            static LOADING_GUARD: std::sync::atomic::AtomicBool =
                std::sync::atomic::AtomicBool::new(false);
            if LOADING_GUARD.swap(true, std::sync::atomic::Ordering::SeqCst) {
                return Err("AI module is still initializing".to_string());
            }
            let _reset = ResetOnDrop(&LOADING_GUARD);
            let loaded = crate::routes::ai_chat_split::ensure_ai_chat_loaded().await;
            drop(_reset);
            if !loaded {
                return Err("Failed to load AI Chat module".to_string());
            }
            let Some(port) = lifecycle::ai_client_port() else {
                return Err("AI Chat port unavailable".to_string());
            };
            port.complete(req).await
        })
    }

    fn open_quick_drawer(&self, context_title: String, initial_prompt: String) {
        lifecycle::open_quick_ai_payload(lifecycle::QuickAiPayload {
            kind: lifecycle::AiContextKind::Custom,
            title: context_title,
            subtitle: None,
            excerpt: String::new(),
            system_context: String::new(),
            source_path: None,
            suggested_prompts: Vec::new(),
            auto_prompt: Some(initial_prompt),
        });
    }
}

struct LazyGroupQueryPort;

impl lifecycle::GroupQueryPort for LazyGroupQueryPort {
    fn fetch_user_groups(
        &self,
    ) -> lifecycle::LocalBoxFuture<'static, Result<Vec<lifecycle::GroupSummary>, String>> {
        Box::pin(async move {
            static LOADING_GUARD: std::sync::atomic::AtomicBool =
                std::sync::atomic::AtomicBool::new(false);
            if LOADING_GUARD.swap(true, std::sync::atomic::Ordering::SeqCst) {
                return Err("Groups module is still initializing".to_string());
            }
            let _reset = ResetOnDrop(&LOADING_GUARD);
            let loaded = crate::routes::social_spaces_split::ensure_social_spaces_loaded().await;
            drop(_reset);
            if !loaded {
                return Err("Failed to load Social Spaces module".to_string());
            }
            let Some(port) = lifecycle::group_query_port() else {
                return Err("Group query port unavailable".to_string());
            };
            port.fetch_user_groups().await
        })
    }
}

#[cfg(feature = "marketplace")]
struct RootShopWalletSettlementPort;

#[cfg(feature = "marketplace")]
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
        require_spv_if_confirmed: bool,
    ) -> lifecycle::LocalBoxFuture<'static, Result<lifecycle::BchPaymentVerification, String>> {
        Box::pin(async move {
            #[cfg(feature = "bch")]
            {
                let v = crate::stores::bch::verify_bch_payment(
                    &txid,
                    &addrs,
                    expected_sats,
                    min_ts,
                    require_spv_if_confirmed,
                )
                .await?;
                Ok(lifecycle::BchPaymentVerification {
                    paid_sats: v.paid_sats,
                    confirmations: v.confirmations,
                    confirmed: v.confirmed,
                    double_spend_detected: v.double_spend_detected,
                    spv_merkle_verified: v.spv_merkle_verified,
                })
            }
            #[cfg(not(feature = "bch"))]
            {
                let _ = (txid, addrs, expected_sats, min_ts, require_spv_if_confirmed);
                Err("Bitcoin Cash wallet is not enabled".to_string())
            }
        })
    }

    fn is_spark_wallet_ready(&self) -> bool {
        #[cfg(feature = "spark")]
        {
            use crate::stores::spark;
            spark::is_wallet_ready()
                || (spark::has_active_spark_key()
                    && spark::has_effective_api_key()
                    && spark::check_terms_accepted())
        }
        #[cfg(not(feature = "spark"))]
        {
            false
        }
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

#[cfg(any(
    feature = "cashu",
    feature = "scruple",
    feature = "bch",
    feature = "btc",
    feature = "spark"
))]
fn truncate_clink_offer_middle(s: &str, head: usize, tail: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= head + tail + 1 {
        return s.to_string();
    }
    let left: String = chars[..head].iter().collect();
    let right: String = chars[chars.len().saturating_sub(tail)..].iter().collect();
    format!("{left}…{right}")
}

/// Zero-wallets-chunk inline renderer for `noffer1…` CLINK Offer pointers in feeds,
/// DMs, and articles. Renders immediately before `/wallet` loads and mounts
/// [`crate::routes::wallets_split::ClinkOfferPaySheetLazy`] on click so
/// `nostrblue-wallets-ui` UI code is never linked into `main.wasm`.
#[cfg(any(
    feature = "cashu",
    feature = "scruple",
    feature = "bch",
    feature = "btc",
    feature = "spark"
))]
#[component]
fn ClinkOfferCardLazy(offer_bech32: String) -> Element {
    use nostrblue_protocol::clink::{ClinkPointerParser, OfferPriceType};
    use nostrblue_protocol::nip99_commerce::format_sats_exact;

    let mut sheet_open = use_signal(|| false);
    let parsed = ClinkPointerParser::parse_offer(offer_bech32.trim());

    let (title, badge) = match parsed.as_ref() {
        Some(offer) => match (offer.price_type, offer.price_sats) {
            (OfferPriceType::Fixed, Some(sats)) => ("CLINK Lightning Offer", format_sats_exact(sats)),
            (OfferPriceType::Fixed, None) => ("CLINK Lightning Offer", "Fixed".to_string()),
            (OfferPriceType::Variable, _) => ("CLINK Lightning Offer", "Variable".to_string()),
            (OfferPriceType::Spontaneous, _) => ("CLINK Lightning Tip", "Any amount".to_string()),
        },
        None => ("CLINK Offer", "Invalid".to_string()),
    };

    rsx! {
        div {
            class: "my-2 rounded-2xl border border-orange-500/25 bg-card/85 p-3.5 flex flex-wrap items-center justify-between gap-3",
            onclick: move |evt| evt.stop_propagation(),
            div { class: "flex items-center gap-3 min-w-0",
                div { class: "w-9 h-9 rounded-full bg-orange-500/12 text-orange-600 dark:text-orange-400 flex items-center justify-center shrink-0",
                    crate::components::icons::BoltIcon { class: "w-4 h-4".to_string() }
                }
                div { class: "min-w-0",
                    div { class: "flex flex-wrap items-center gap-1.5",
                        span { class: "text-sm font-semibold text-foreground", "{title}" }
                        span { class: "px-2 py-0.5 rounded-full bg-orange-500/12 text-orange-700 dark:text-orange-300 text-[11px] font-semibold font-mono tabular-nums",
                            "{badge}"
                        }
                    }
                    div { class: "text-xs font-mono text-muted-foreground truncate",
                        "{truncate_clink_offer_middle(&offer_bech32, 14, 8)}"
                    }
                }
            }

            div { class: "flex items-center gap-1.5 shrink-0",
                nostrblue_shared_ui::components::copy_button::CopyButton {
                    value: offer_bech32.clone(),
                    label: Some("Copy".to_string()),
                }
                if parsed.is_some() {
                    button {
                        r#type: "button",
                        class: "px-3 py-1.5 rounded-xl bg-orange-600 hover:bg-orange-500 text-white text-xs font-semibold transition cursor-pointer",
                        onclick: move |_| sheet_open.set(true),
                        "Pay Offer"
                    }
                }
            }

            if *sheet_open.read() {
                crate::routes::wallets_split::ClinkOfferPaySheetLazy {
                    open: sheet_open,
                    offer_bech32: offer_bech32.clone(),
                    on_close: move |_| sheet_open.set(false),
                }
            }
        }
    }
}

#[component]
fn RootEventReactionButton(props: nostrblue_shared_ui::EventReactionButtonProps) -> Element {
    let mut reaction = crate::hooks::use_reaction(props.event_id.clone(), props.author_pubkey.clone(), None);
    let min_like_count = props.min_like_count;
    use_effect(use_reactive(&min_like_count, move |floor| {
        let current = *reaction.like_count.peek();
        if floor > current {
            reaction.like_count.set(floor);
        }
    }));

    if props.pill_style {
        let is_liked = *reaction.is_liked.read();
        let like_count = (*reaction.like_count.read()).max(props.min_like_count);
        let is_pending = matches!(*reaction.state.read(), crate::hooks::ReactionState::Pending);
        let btn_class = if !props.button_class.is_empty() {
            props.button_class.clone()
        } else if is_liked {
            "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium bg-rose-500/15 text-rose-600 dark:text-rose-400 border border-rose-500/30 transition cursor-pointer disabled:opacity-50".to_string()
        } else {
            "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium bg-muted/60 text-muted-foreground hover:text-foreground hover:bg-accent border border-border/60 transition cursor-pointer disabled:opacity-50".to_string()
        };
        return rsx! {
            button {
                r#type: "button",
                class: "{btn_class}",
                disabled: !props.has_signer || is_pending,
                onclick: move |_| reaction.toggle_like.call(()),
                crate::components::icons::HeartIcon {
                    class: props.icon_class.clone(),
                    filled: is_liked,
                }
                if like_count > 0 {
                    span { class: "tabular-nums {props.count_class}", "{like_count}" }
                }
            }
        };
    }

    rsx! {
        crate::components::ReactionButton {
            reaction,
            has_signer: props.has_signer,
            icon_class: props.icon_class,
            button_class: props.button_class,
            count_class: props.count_class,
        }
    }
}

#[component]
fn RootCoordinateCommentsSection(
    props: nostrblue_shared_ui::CoordinateCommentsSectionProps,
) -> Element {
    let root_id = use_memo(use_reactive(&props.root.id, Some));
    let coord_memo = use_memo(use_reactive(&props.coordinate, |c| c));
    let comment_thread = crate::hooks::use_comment_thread_for_coordinate(root_id, coord_memo);

    let pending_reply_opt = props.pending_reply;
    use_effect(move || {
        if let Some(mut pending) = pending_reply_opt {
            let has_pending = pending.read().is_some();
            if has_pending
                && let Some(ev) = pending.write().take()
            {
                comment_thread.add.call(ev);
            }
        }
    });

    let on_count_change = props.on_count_change;
    use_effect(move || {
        let total = comment_thread.known_total();
        if let Some(cb) = on_count_change {
            cb.call(total);
        }
    });

    rsx! {
        crate::components::viewers::comment_thread_section::CommentThreadSection {
            thread: comment_thread,
            root: props.root,
            reply_root: props.reply_root,
            cached_muted_posts: props.cached_muted_posts,
            cached_blocked_users: props.cached_blocked_users,
            cached_muted_words: props.cached_muted_words,
            trailing: props.trailing,
        }
    }
}

struct RootEngagementPort;

impl RootEngagementPort {
    fn article_cache_key(scope: lifecycle::ArticleFeedCacheScope) -> crate::feeds::cache::FeedCacheKey {
        match scope {
            lifecycle::ArticleFeedCacheScope::Following { pubkey } => {
                crate::feeds::cache::FeedCacheKey::Articles { pubkey }
            }
            lifecycle::ArticleFeedCacheScope::Global { wot_only: false } => {
                crate::feeds::cache::FeedCacheKey::ArticlesGlobal
            }
            lifecycle::ArticleFeedCacheScope::Global { wot_only: true } => {
                crate::feeds::cache::FeedCacheKey::ArticlesGlobal.with_fingerprint("wot")
            }
        }
    }

    fn video_cache_key(scope: lifecycle::VideoFeedCacheScope) -> crate::feeds::cache::FeedCacheKey {
        match scope {
            lifecycle::VideoFeedCacheScope::VideosFollowing { pubkey } => {
                crate::feeds::cache::FeedCacheKey::Videos { pubkey }
            }
            lifecycle::VideoFeedCacheScope::VideosGlobal { wot_only } => {
                let fp = if wot_only { "wot" } else { "all" };
                crate::feeds::cache::FeedCacheKey::VideosGlobal.with_fingerprint(fp)
            }
            lifecycle::VideoFeedCacheScope::VertsFollowing { pubkey } => {
                crate::feeds::cache::FeedCacheKey::Verts { pubkey }
            }
            lifecycle::VideoFeedCacheScope::VertsGlobal { wot_only } => {
                let fp = if wot_only { "wot" } else { "all" };
                crate::feeds::cache::FeedCacheKey::VertsGlobal.with_fingerprint(fp)
            }
        }
    }
}

impl lifecycle::EngagementPort for RootEngagementPort {
    fn fetch_interaction_counts_batch(
        &self,
        event_ids: Vec<nostr::event::EventId>,
        timeout_secs: u64,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<
            std::collections::HashMap<
                String,
                nostrblue_core::services::interaction_counts::InteractionCounts,
            >,
            String,
        >,
    > {
        Box::pin(async move {
            crate::services::aggregation::fetch_interaction_counts_batch(
                event_ids,
                std::time::Duration::from_secs(timeout_secs),
            )
            .await
        })
    }

    fn fetch_interaction_counts_batch_micro(
        &self,
        event_ids: Vec<nostr::event::EventId>,
        timeout_secs: u64,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<
            std::collections::HashMap<
                String,
                nostrblue_core::services::interaction_counts::InteractionCounts,
            >,
            String,
        >,
    > {
        Box::pin(async move {
            crate::services::aggregation::fetch_interaction_counts_batch_micro(
                event_ids,
                std::time::Duration::from_secs(timeout_secs),
            )
            .await
        })
    }

    fn fetch_local_db_counts(
        &self,
        event_ids: Vec<nostr::event::EventId>,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        std::collections::HashMap<
            String,
            nostrblue_core::services::interaction_counts::InteractionCounts,
        >,
    > {
        Box::pin(async move {
            crate::services::aggregation::fetch_local_db_counts(&event_ids).await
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

    fn allowed_zap_recipients(&self, event: &nostr::event::Event) -> Vec<nostr::key::PublicKey> {
        crate::services::aggregation::allowed_zap_recipients(event)
    }

    fn verified_zap_to(
        &self,
        receipt: &nostr::event::Event,
        target_event_id: &nostr::event::EventId,
        recipient_pubkey: &nostr::key::PublicKey,
    ) -> Option<lifecycle::VerifiedZapSummary> {
        let zap = crate::services::aggregation::verified_zap_to(
            receipt,
            target_event_id,
            recipient_pubkey,
        )
        .ok()?;
        Some(lifecycle::VerifiedZapSummary {
            amount_sats: zap.amount_sats(),
            amount_msats: zap.amount_msats,
            sender: zap.sender,
            recipient: Some(zap.recipient),
            comment: None,
        })
    }

    fn verified_zap_for_recipients(
        &self,
        receipt: &nostr::event::Event,
        target_event_id: Option<&nostr::event::EventId>,
        allowed: &[nostr::key::PublicKey],
    ) -> Option<lifecycle::VerifiedZapSummary> {
        let zap = crate::services::aggregation::verified_zap_for_recipients(
            receipt,
            target_event_id,
            allowed,
        )?;
        Some(lifecycle::VerifiedZapSummary {
            amount_sats: zap.amount_sats(),
            amount_msats: zap.amount_msats,
            sender: zap.sender,
            recipient: Some(zap.recipient),
            comment: None,
        })
    }

    fn verified_zap_for_coordinate_recipients(
        &self,
        receipt: &nostr::event::Event,
        expected_coord: Option<&str>,
        allowed: Option<&[nostr::key::PublicKey]>,
    ) -> Option<(lifecycle::VerifiedZapSummary, String)> {
        let (zap, coord) = crate::services::aggregation::verified_zap_for_coordinate_recipients(
            receipt,
            expected_coord,
            allowed,
        )?;
        Some((
            lifecycle::VerifiedZapSummary {
                amount_sats: zap.amount_sats(),
                amount_msats: zap.amount_msats,
                sender: zap.sender,
                recipient: Some(zap.recipient),
                comment: None,
            },
            coord,
        ))
    }

    fn verified_zap_with_comment_for_coordinate(
        &self,
        receipt: &nostr::event::Event,
        expected_coord: Option<&str>,
        allowed: Option<&[nostr::key::PublicKey]>,
    ) -> Option<(lifecycle::VerifiedZapSummary, String)> {
        let (zap, coord, comment) =
            crate::services::aggregation::verified_zap_with_comment_for_coordinate(
                receipt,
                expected_coord,
                allowed,
            )?;
        Some((
            lifecycle::VerifiedZapSummary {
                amount_sats: zap.amount_sats(),
                amount_msats: zap.amount_msats,
                sender: zap.sender,
                recipient: Some(zap.recipient),
                comment,
            },
            coord,
        ))
    }

    fn resolve_coordinate_zap_recipients(
        &self,
        coordinate: String,
    ) -> lifecycle::LocalBoxFuture<'static, Vec<nostr::key::PublicKey>> {
        Box::pin(async move {
            let client = crate::stores::nostr_client::get_client();
            crate::services::aggregation::resolve_coordinate_zap_recipients(
                client.as_ref(),
                &coordinate,
            )
            .await
        })
    }

    fn verified_zap_for_coordinate_map(
        &self,
        receipt: &nostr::event::Event,
        allowed_by_coord: &std::collections::HashMap<String, Vec<nostr::key::PublicKey>>,
    ) -> Option<(lifecycle::VerifiedZapSummary, String)> {
        let (zap, coord) = crate::services::aggregation::verified_zap_for_coordinate_map(
            receipt,
            allowed_by_coord,
        )?;
        Some((
            lifecycle::VerifiedZapSummary {
                amount_sats: zap.amount_sats(),
                amount_msats: zap.amount_msats,
                sender: zap.sender,
                recipient: Some(zap.recipient),
                comment: None,
            },
            coord,
        ))
    }

    fn search_articles(
        &self,
        query: String,
        limit: usize,
    ) -> lifecycle::LocalBoxFuture<'static, Result<Vec<nostr::event::Event>, String>> {
        Box::pin(async move {
            let contacts = crate::services::search::content_search::get_contact_pubkeys().await;
            let results = crate::services::search::content_search::search_articles(
                &query, limit, &contacts,
            )
            .await?;
            Ok(results.into_iter().map(|r| r.event).collect())
        })
    }

    fn fetch_user_interests(&self) -> lifecycle::LocalBoxFuture<'static, Vec<String>> {
        Box::pin(async move {
            let Some(pubkey_hex) = crate::stores::auth_store::get_pubkey() else {
                return Vec::new();
            };
            let Ok(pk) = nostr::key::PublicKey::from_hex(&pubkey_hex) else {
                return Vec::new();
            };
            let filter = nostr::filter::Filter::new()
                .kind(nostr::event::Kind::Interests)
                .author(pk)
                .limit(1);
            let Ok(events) = crate::stores::nostr_client::fetch(
                filter,
                crate::stores::nostr_client::FetchProfile::Ui,
            )
            .await
            else {
                return Vec::new();
            };
            let Some(latest) = events.into_iter().max_by_key(|e| e.created_at) else {
                return Vec::new();
            };
            let mut seen = std::collections::HashSet::new();
            let mut tags = Vec::new();
            for tag in latest.tags.iter() {
                if tag.kind() == "t"
                    && let Some(val) = tag.content()
                {
                    let norm = val.trim().trim_start_matches('#').to_ascii_lowercase();
                    if !norm.is_empty() && seen.insert(norm.clone()) {
                        tags.push(norm);
                    }
                }
            }
            tags
        })
    }

    fn push_optimistic_event(&self, event: nostr::event::Event) {
        crate::feeds::cache::push_optimistic_feed_item(crate::feeds::types::FeedItem::original(
            event,
        ));
    }

    fn drain_optimistic_articles(&self) -> Vec<nostr::event::Event> {
        crate::feeds::cache::drain_optimistic_feed_items_matching(|item| {
            item.event().kind == nostr::event::Kind::LongFormTextNote
        })
        .into_iter()
        .map(|item| item.event().clone())
        .collect()
    }

    fn load_cached_article_feed(
        &self,
        scope: lifecycle::ArticleFeedCacheScope,
        limit: usize,
    ) -> lifecycle::LocalBoxFuture<'static, Vec<nostr::event::Event>> {
        Box::pin(async move {
            let key = Self::article_cache_key(scope);
            crate::feeds::cache::load_cached_feed(&key, limit)
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|item| item.event().clone())
                .collect()
        })
    }

    fn store_cached_article_feed(
        &self,
        scope: lifecycle::ArticleFeedCacheScope,
        events: Vec<nostr::event::Event>,
    ) -> lifecycle::LocalBoxFuture<'static, ()> {
        Box::pin(async move {
            let key = Self::article_cache_key(scope);
            let items: Vec<crate::feeds::types::FeedItem> = events
                .into_iter()
                .map(crate::feeds::types::FeedItem::original)
                .collect();
            let _ = crate::feeds::cache::store_feed_items(&key, &items).await;
        })
    }

    fn load_cached_video_feed(
        &self,
        scope: lifecycle::VideoFeedCacheScope,
        limit: usize,
    ) -> lifecycle::LocalBoxFuture<'static, Vec<nostr::event::Event>> {
        Box::pin(async move {
            let key = Self::video_cache_key(scope);
            crate::feeds::cache::load_cached_feed(&key, limit)
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|item| item.event().clone())
                .collect()
        })
    }

    fn store_cached_video_feed(
        &self,
        scope: lifecycle::VideoFeedCacheScope,
        events: Vec<nostr::event::Event>,
    ) -> lifecycle::LocalBoxFuture<'static, ()> {
        Box::pin(async move {
            let key = Self::video_cache_key(scope);
            let items: Vec<crate::feeds::types::FeedItem> = events
                .into_iter()
                .map(crate::feeds::types::FeedItem::original)
                .collect();
            let _ = crate::feeds::cache::store_feed_items(&key, &items).await;
        })
    }

    fn invalidate_interaction_counts(&self, event_id: &str) {
        crate::services::aggregation::invalidate_interaction_counts(event_id);
    }
}

#[cfg(all(feature = "mostro", feature = "cashu"))]
pub(crate) fn xonly_hex_to_cashu_pubkey_hex(xonly_hex: &str) -> Result<String, String> {
    let trimmed = xonly_hex.trim();
    if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!(
            "Expected 64-char x-only hex pubkey, got {} chars",
            trimmed.len()
        ));
    }
    nostrblue_protocol::cashu_types::parse_cashu_p2pk_pubkey_hex(trimmed)
}

#[cfg(all(feature = "mostro", feature = "cashu"))]
pub(crate) fn build_2of3_escrow_conditions(
    buyer_xonly_hex: &str,
    seller_xonly_hex: &str,
    mostro_xonly_hex: &str,
    locktime_secs: u64,
) -> Result<nostrblue_protocol::cashu_types::CashuSpendingConditionsSpec, String> {
    let p_b = xonly_hex_to_cashu_pubkey_hex(buyer_xonly_hex)?;
    let p_s = xonly_hex_to_cashu_pubkey_hex(seller_xonly_hex)?;
    let p_m = xonly_hex_to_cashu_pubkey_hex(mostro_xonly_hex)?;
    if p_b == p_s || p_b == p_m || p_s == p_m {
        return Err("Buyer, seller, and daemon pubkeys must be distinct.".to_string());
    }
    Ok(nostrblue_protocol::cashu_types::CashuSpendingConditionsSpec {
        data_pubkey_hex: p_b,
        locktime: Some(locktime_secs),
        pubkeys_hex: Some(vec![p_s.clone(), p_m]),
        refund_keys_hex: Some(vec![p_s]),
        num_sigs: Some(2),
        sig_all: false,
        num_sigs_refund: Some(1),
    })
}

#[cfg(feature = "mostro")]
struct RootMostroHostPort;

#[cfg(feature = "mostro")]
impl lifecycle::MostroHostPort for RootMostroHostPort {
    fn has_accepted_app_terms(&self) -> bool {
        crate::stores::onboarding::has_accepted_app_terms()
    }

    fn load_funds_mnemonic(&self) -> Option<zeroize::Zeroizing<String>> {
        crate::stores::onboarding::load_funds_mnemonic()
            .map(|z| zeroize::Zeroizing::new(z.as_ref().to_string()))
    }

    fn open_funds_key_modal(&self) {
        *crate::stores::onboarding::FUNDS_KEY_MODAL_OPEN.write() = true;
    }

    fn funds_key_modal_open_reactive(&self) -> bool {
        *crate::stores::onboarding::FUNDS_KEY_MODAL_OPEN.read()
    }

    fn enqueue_mostro_prefs(&self) -> lifecycle::LocalBoxFuture<'static, ()> {
        Box::pin(async {
            crate::stores::user_prefs::sidecar::enqueue_mostro_from_signals().await;
        })
    }

    fn publish_mostro_prefs_now(&self) -> lifecycle::LocalBoxFuture<'static, Result<(), String>> {
        Box::pin(async { crate::stores::user_prefs::sidecar::publish_mostro_now().await })
    }

    fn publish_main_prefs_now(&self) -> lifecycle::LocalBoxFuture<'static, Result<(), String>> {
        Box::pin(async { crate::stores::user_prefs::sidecar::publish_main_now().await })
    }

    fn resolve_terms_acceptance(
        &self,
        cached: bool,
        blob_says_accepted: fn() -> bool,
        legacy: lifecycle::LocalBoxFuture<'static, Result<bool, String>>,
    ) -> lifecycle::LocalBoxFuture<'static, Result<bool, String>> {
        Box::pin(async move {
            crate::stores::user_prefs::migration::resolve_terms_acceptance(
                cached,
                blob_says_accepted,
                legacy,
            )
            .await
        })
    }

    fn dispatch_trade_os_alert(&self, title: &str, body: &str, now_ts: u64) {
        crate::stores::ui::notifications::dispatch_category_os_alert(
            nostrblue_protocol::notification_policy::AlertCategory::Trade,
            crate::platform::os_notify::NotifyKind::Trade,
            &format!("mostro-{now_ts}"),
            None,
            Some("mostro"),
            now_ts,
            None,
            title,
            body,
            Some("/mostro"),
            true,
            true,
            false,
        );
    }

    #[cfg(feature = "cashu")]
    fn cashu_mints(&self) -> Vec<String> {
        crate::stores::cashu::get_mints()
    }

    #[cfg(feature = "cashu")]
    fn cashu_mint_spendable_balance(&self, mint_url: &str) -> u64 {
        crate::stores::cashu::get_mint_spendable_balance(mint_url)
    }

    #[cfg(feature = "cashu")]
    fn cashu_create_mint_quote(
        &self,
        mint_url: String,
        sats: u64,
        desc: Option<String>,
    ) -> lifecycle::LocalBoxFuture<'static, Result<String, String>> {
        Box::pin(async move {
            let quote =
                crate::stores::cashu::lightning::create_mint_quote(mint_url, sats, desc).await?;
            Ok(quote.invoice)
        })
    }

    #[cfg(feature = "cashu")]
    fn cashu_mint_all_pending_quotes(&self) -> lifecycle::LocalBoxFuture<'static, (usize, u64)> {
        Box::pin(async { crate::stores::cashu::mint_all_pending_quotes().await })
    }

    #[cfg(feature = "cashu")]
    fn cashu_lock_2of3_escrow(
        &self,
        mint_url: String,
        amount_sats: u64,
        buyer_pk: String,
        seller_pk: String,
        node_pk: String,
        locktime_secs: u64,
    ) -> lifecycle::LocalBoxFuture<'static, Result<String, String>> {
        Box::pin(async move {
            let conditions =
                build_2of3_escrow_conditions(&buyer_pk, &seller_pk, &node_pk, locktime_secs)?;
            // `mostrod` requires the locked 2-of-3 Cashu token to equal `order.amount`
            // exactly (`include_fee: false`); mint swap input fees are paid from the
            // seller's wallet balance/change instead of inflating the escrow token.
            crate::stores::cashu::send::send_exact_escrow_tokens_with_conditions(
                mint_url,
                amount_sats,
                conditions,
                false,
            )
            .await
        })
    }

    #[cfg(feature = "cashu")]
    fn cashu_sign_escrow_token(
        &self,
        token_str: &str,
        trade_secret_hex: &str,
        mint_url_hint: Option<String>,
        expected_escrow: Option<&lifecycle::MostroCashuEscrowSpec>,
    ) -> Result<lifecycle::MostroCashuSignedBundle, String> {
        use nostrblue_protocol::cashu_types::{
            decode_cashu_token_offline, parse_nut10_p2pk_secret,
            secret_key_hex_to_xonly_pubkey_hex, sign_cashu_message_schnorr,
            validate_escrow_token_2of3_structure,
        };

        let decoded = decode_cashu_token_offline(token_str.trim())
            .map_err(|e| format!("Invalid Cashu escrow token: {e}"))?;
        if decoded.secrets.is_empty() {
            return Err("Cashu escrow token contains no proofs.".to_string());
        }
        let our_xonly = secret_key_hex_to_xonly_pubkey_hex(trade_secret_hex)?;
        if let Some(spec) = expected_escrow {
            validate_escrow_token_2of3_structure(
                &decoded,
                &spec.buyer_pk,
                &spec.seller_pk,
                &spec.node_pk,
                spec.canonical_mint_url.as_deref(),
                spec.expected_sats,
                spec.min_locktime_secs,
            )?;
        }
        // Always enforce NUT-11 2-of-3 P2PK invariants + signer membership at the signing boundary
        // so this method can never act as an arbitrary BIP-340 Schnorr signing oracle.
        let mut seen_secrets = std::collections::HashSet::with_capacity(decoded.secrets.len());
        for (idx, secret) in decoded.secrets.iter().enumerate() {
            if !seen_secrets.insert(secret.as_str()) {
                return Err(format!(
                    "Cashu escrow token contains a duplicate proof secret at index {idx}."
                ));
            }
            let cond = parse_nut10_p2pk_secret(secret).map_err(|e| {
                format!("Refusing to sign non-NUT-11 P2PK proof secret at index {idx}: {e}")
            })?;
            if cond.sig_all || cond.num_sigs != Some(2) {
                return Err(format!(
                    "Refusing to sign proof {idx}: expected 2-of-3 P2PK SIG_INPUTS."
                ));
            }
            let mut key_set = std::collections::HashSet::with_capacity(3);
            key_set.insert(cond.data_pubkey_hex[2..].to_string());
            if let Some(ref extra) = cond.pubkeys_hex {
                for pk in extra {
                    key_set.insert(pk[2..].to_string());
                }
            }
            if key_set.len() != 3 || !key_set.contains(&our_xonly) {
                return Err(format!(
                    "Refusing to sign proof {idx}: our trade pubkey is not part of a valid 3-key P2PK lock."
                ));
            }
        }
        let mut signatures = Vec::with_capacity(decoded.secrets.len());
        for secret in decoded.secrets {
            let sig = sign_cashu_message_schnorr(trade_secret_hex, secret.as_bytes())
                .map_err(|e| format!("Failed to sign Cashu proof secret: {e}"))?;
            signatures.push((secret, sig));
        }
        let mint_url = if decoded.mint_url.is_empty() {
            mint_url_hint
        } else {
            Some(decoded.mint_url)
        };
        Ok(lifecycle::MostroCashuSignedBundle {
            token: token_str.trim().to_string(),
            mint_url,
            signatures,
        })
    }

    #[cfg(feature = "cashu")]
    fn cashu_sweep_escrow_token(
        &self,
        token_str: String,
        external_sigs: Vec<(String, String)>,
        trade_secret_hex: String,
        mint_url_hint: Option<String>,
        expected_sats: Option<u64>,
    ) -> lifecycle::LocalBoxFuture<'static, Result<u64, String>> {
        Box::pin(async move {
            crate::stores::cashu::receive::sweep_escrow_token_checked(
                token_str,
                external_sigs,
                trade_secret_hex,
                mint_url_hint,
                expected_sats,
            )
            .await
        })
    }

    #[cfg(feature = "spark")]
    fn spark_receive_state(&self) -> (Option<String>, bool) {
        use crate::stores::spark::{self, SparkWalletStoreStoreExt, SPARK_WALLET};
        let ln_addr = SPARK_WALLET
            .resolve()
            .lightning_address()
            .read()
            .as_ref()
            .map(|a| a.lightning_address.trim().to_string());
        let ready = spark::is_wallet_ready();
        (ln_addr, ready)
    }

    #[cfg(feature = "spark")]
    fn spark_create_bolt11_invoice(
        &self,
        sats: u64,
        desc: String,
        expiry_secs: u32,
    ) -> lifecycle::LocalBoxFuture<'static, Result<String, String>> {
        Box::pin(async move {
            crate::stores::spark::create_bolt11_invoice(Some(sats), Some(desc), Some(expiry_secs))
                .await
        })
    }

    #[cfg(feature = "scruple")]
    fn scruple_is_wallet_ready(&self) -> bool {
        crate::stores::scruple::is_wallet_ready()
    }

    #[cfg(feature = "scruple")]
    fn scruple_allocate_receive_address(&self) -> lifecycle::LocalBoxFuture<'static, Result<String, String>> {
        Box::pin(async { crate::stores::scruple::allocate_receive_address().await })
    }

    #[cfg(feature = "scruple")]
    fn scruple_send_l1(
        &self,
        target: String,
        grains: u64,
        fee_rate_override: Option<u64>,
        fast: bool,
    ) -> lifecycle::LocalBoxFuture<'static, Result<String, String>> {
        Box::pin(async move {
            crate::stores::scruple::send_l1_with_options(&target, grains, fee_rate_override, fast)
                .await
                .map(|s| s.txid)
        })
    }
}

#[cfg(all(test, feature = "mostro", feature = "cashu"))]
mod tests {
    use super::*;

    #[test]
    fn build_2of3_escrow_conditions_matches_mostro_spec() {
        let buyer = nostr::key::Keys::generate().public_key().to_hex();
        let seller = nostr::key::Keys::generate().public_key().to_hex();
        let daemon = nostr::key::Keys::generate().public_key().to_hex();
        let locktime = 1_800_000_000u64;

        let cond = build_2of3_escrow_conditions(&buyer, &seller, &daemon, locktime)
            .expect("valid 2-of-3 conditions");
        assert_eq!(cond.data_pubkey_hex, xonly_hex_to_cashu_pubkey_hex(&buyer).unwrap());
        assert_eq!(cond.num_sigs, Some(2));
        assert!(!cond.sig_all);
        assert_eq!(cond.locktime, Some(locktime));
        assert_eq!(cond.num_sigs_refund, Some(1));
        assert_eq!(
            cond.refund_keys_hex,
            Some(vec![xonly_hex_to_cashu_pubkey_hex(&seller).unwrap()])
        );
        let extra = cond.pubkeys_hex.unwrap();
        assert_eq!(extra.len(), 2);
        assert!(extra.contains(&xonly_hex_to_cashu_pubkey_hex(&seller).unwrap()));
        assert!(extra.contains(&xonly_hex_to_cashu_pubkey_hex(&daemon).unwrap()));

        // Duplicate keys must be rejected
        assert!(build_2of3_escrow_conditions(&buyer, &buyer, &daemon, locktime).is_err());
    }
}

#[cfg(test)]
mod lifecycle_wiring_tests {
    use super::*;

    #[test]
    fn reset_on_drop_clears_loading_guard_on_early_drop_or_unwind() {
        static GUARD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        GUARD.store(true, std::sync::atomic::Ordering::SeqCst);
        {
            let _reset = ResetOnDrop(&GUARD);
            assert!(GUARD.load(std::sync::atomic::Ordering::SeqCst));
        }
        assert!(
            !GUARD.load(std::sync::atomic::Ordering::SeqCst),
            "ResetOnDrop must release LOADING_GUARD on normal scope exit/future drop"
        );

        GUARD.store(true, std::sync::atomic::Ordering::SeqCst);
        let panicked = std::panic::catch_unwind(|| {
            let _reset = ResetOnDrop(&GUARD);
            panic!("simulated panic during chunk load");
        });
        assert!(panicked.is_err());
        assert!(
            !GUARD.load(std::sync::atomic::Ordering::SeqCst),
            "ResetOnDrop must release LOADING_GUARD on unwind"
        );
    }

    #[cfg(feature = "ai_chat")]
    #[test]
    fn lazy_ai_client_port_detects_ppq_account_and_custom_providers() {
        let empty = serde_json::json!({
            "ppq_account": { "credit_id": "abc", "api_key": "", "managed_api_key": null },
            "routstr_api_key": "   ",
            "custom_providers": [{ "api_key": "", "base_url": "https://example.com" }]
        });
        assert!(!ai_credentials_value_is_configured(&empty));

        let ppq_nested = serde_json::json!({
            "ppq_account": { "credit_id": "abc", "api_key": "sk-ppq-live", "managed_api_key": null }
        });
        assert!(ai_credentials_value_is_configured(&ppq_nested));

        let ppq_managed = serde_json::json!({
            "ppq_account": { "credit_id": "abc", "api_key": "", "managed_api_key": "sk-managed" }
        });
        assert!(ai_credentials_value_is_configured(&ppq_managed));

        let custom_valid = serde_json::json!({
            "custom_providers": [{ "api_key": "sk-custom", "base_url": "https://api.example.com/v1" }]
        });
        assert!(ai_credentials_value_is_configured(&custom_valid));
    }

    #[cfg(feature = "native")]
    #[test]
    fn register_all_registers_downloads_runtime_port_on_native_boot() {
        register_all();
        assert!(
            nostrblue_core::lifecycle::downloads_runtime_port().is_some(),
            "native boot register_all() must register AudioDownloadsRuntimePort before any audio route mounts"
        );
    }
}
