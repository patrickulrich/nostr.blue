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
    render_cashu_token_card, render_generic_nostr_preview_card, render_naddr_embed,
    render_scruple_token_card, register_cashu_token_renderer, register_event_embed,
    register_naddr_embed, register_nostr_blue_url_renderer, register_nostr_uri_renderer,
    register_rich_content_renderer, register_scruple_token_renderer, try_render_event_embed,
    try_render_naddr_embed, try_render_nostr_blue_url, EventEmbedProps, NaddrEmbedProps,
    NostrUriRenderer, RichContent, RichContentProps,
};
pub use ports::{
    register_highlight_card_renderer, register_mini_map_renderer,
    register_mobile_menu_trigger_renderer, register_share_modal_renderer,
    register_verse_card_modal_renderer, HighlightCard, HighlightCardProps, HighlightCardSkeleton,
    MiniMap, MiniMapProps, MobileMenuAvatarTrigger, PendingImageAttachment, ShareKind, ShareModal,
    ShareModalProps, ShareTarget, VerseCardModal, VerseCardModalProps,
};
