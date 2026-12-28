//! Reusable Nostr UI widgets, Composer primitives, ViewerShell, Shared Reader
//! Kit, and `NostrEntityEmbedRegistry` for `nostr.blue`.

#![allow(non_snake_case)]

pub use nostrblue_core::{
    error, hooks, lifecycle, map_query, platform, route_paths, services, stores, utils,
};

pub mod components;
pub mod embed_registry;
pub mod ports;

pub use components::*;
pub use embed_registry::{
    render_cashu_token_card, render_clink_offer_card, render_generic_nostr_preview_card,
    render_naddr_embed, render_scruple_token_card, register_cashu_token_renderer,
    register_clink_offer_renderer, register_event_embed, register_naddr_embed,
    register_nostr_blue_url_renderer, register_nostr_uri_renderer,
    register_rich_content_renderer, register_scruple_token_renderer, try_render_event_embed,
    try_render_naddr_embed, try_render_nostr_blue_url, EventEmbedProps, NaddrEmbedProps,
    NostrUriRenderer, RichContent, RichContentProps,
};
pub use ports::{
    is_target_pinned_reactive, register_attestation_summary_pill_renderer,
    register_cashu_send_lightning_modal_renderer, register_content_menu_renderer,
    register_coordinate_comments_section_renderer, register_dinner_party_menu_section_renderer,
    register_domain_boards_rail_renderer, register_entity_rating_summary_renderer,
    register_entity_ratings_list_renderer, register_event_reaction_button_renderer,
    register_gif_picker_renderer, register_highlight_card_renderer,
    register_live_stream_recipe_panel_renderer, register_login_modal_renderer,
    register_mini_map_renderer, register_mobile_menu_trigger_renderer,
    register_nostr_mention_dialog_renderer, register_note_card_renderer,
    register_pin_save_button_renderer, register_pin_to_board_modal_renderer,
    register_poll_card_renderer, register_poll_creator_modal_renderer,
    register_reply_composer_renderer, register_scruplepay_checkout_modal_renderer,
    register_settings_shell_renderer, register_share_modal_renderer,
    register_shop_product_card_renderer, register_target_pinned_checker,
    register_terms_acceptance_modal_renderer, register_verse_card_modal_renderer,
    register_weather_radar_controls_renderer, register_zap_modal_renderer,
    AttestationSummaryPill, AttestationSummaryPillProps, CashuSendLightningModal,
    CashuSendLightningModalProps, ContentMenu, ContentMenuProps, ContentMenuType,
    CoordinateCommentsSection, CoordinateCommentsSectionProps, DinnerPartyMenuSection,
    DinnerPartyMenuSectionProps, DomainBoardsRail, DomainBoardsRailProps, EntityRatingSummary,
    EntityRatingSummaryProps, EntityRatingsList, EntityRatingsListProps, EventReactionButton,
    EventReactionButtonProps, GifPicker, GifPickerProps, HighlightCard, HighlightCardProps,
    HighlightCardSkeleton, LiveStreamRecipePanel, LiveStreamRecipePanelProps, LoginModal,
    LoginModalProps, MentionSelection, MiniMap, MiniMapProps, MobileMenuAvatarTrigger,
    NostrMentionDialog, NostrMentionDialogProps, NoteCard, NoteCardProps, PendingImageAttachment, PinReferencePort,
    PinSaveButton, PinSaveButtonProps, PinToBoardModal, PinToBoardModalProps, PollCard,
    PollCardProps, PollCreatorModal, PollCreatorModalProps, ReplyComposer, ReplyComposerProps,
    ScruplePayCheckoutModal, ScruplePayCheckoutModalProps, SettingsCategoryPort, SettingsShell,
    SettingsShellProps, ShareKind, ShareModal, ShareModalProps, ShareTarget, ShopProductCard,
    ShopProductCardProps, TermsAcceptanceModal, TermsAcceptanceModalProps, TermsPort,
    VerseCardModal, VerseCardModalProps, WeatherRadarControls, WeatherRadarControlsProps,
    ZapModal, ZapModalProps,
};
