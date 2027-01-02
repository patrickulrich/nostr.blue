//! Pure Nostr protocol, NIP/NKBIP parsers, content parsing, validation, and
//! formatting utilities for nostr.blue (zero Dioxus, platform, or store dependencies).

pub mod anti_spam;
pub mod article_meta;
pub mod attestations;
pub mod audio;
pub mod bch_types;
pub mod cashu_types;
pub mod close_friends;
pub mod code_diff;
pub mod code_highlight;
pub mod content_filter;
pub mod data_state;
pub mod date_math;
pub mod deep_links;
pub mod duration;
pub mod error;
pub mod event;
pub mod fitness_insights;
pub mod format;
pub mod games;
pub mod games_registry;
pub mod hidden_words;
pub mod ics_rrule;
pub mod identicon;
pub mod list_kinds;
pub mod local_blob;
pub mod marmot_link_safety;
pub mod marmot_media;
pub mod marmot_types;
pub mod messaging_types;
pub mod private_lists;
pub mod media;
pub mod media_placeholder;
pub mod media_strip;
pub mod mention_ranges;
pub mod thumbhash;
pub mod nip13_policy;
pub mod nip68;
pub mod nip84_display;
pub mod nip85;
pub mod nips;
pub mod nips_registry;
pub mod nkbips;
pub mod nsite;
pub mod notification_nip78;
pub mod notification_policy;
pub mod ots;
pub mod owner_attestation;
pub mod pagination;
pub mod parsing;
pub mod path_validation;
pub mod pinboards;
pub mod ratings;
pub mod recipes;
pub mod scruple_types;
pub mod sort;
pub mod stories;
pub mod text;
pub mod topics;
pub mod validation;
pub mod video_kinds;
pub mod wallet_keys;
pub mod wallet_uri;
pub mod workout_merger;
pub mod zap_splits;
pub mod zeroize_string;

#[cfg(feature = "chess")]
pub use nips::chess;
pub use nips::clink;
pub use nips::{
    bch_tips, bch_uri, nip101e, nip15, nip17_media, nip19, nip36, nip48, nip49, nip52,
    nip53, nip54, nip57_private, nip66, nip73, nip99_commerce, scruple_tips, scruple_uri,
    spark_uri, zap_poll,
};
pub use nkbips::{nkbip03, nkbip04, nkbip06, nkbip08};
pub use audio::{blip10, opml, pc20_favorites, podcast};
pub use parsing::{
    asciidoc_markdown, content_parser, djot, latex, markdown, mention_extractor, nostr_entities,
};
pub use recipes::{recipe, recipe_tags};
pub use data_state::DataState;
pub use error::log_fetch_error;
pub use format::{
    format_bytes, format_sats_compact, html_escape, safe_slice, truncate_pubkey,
};
pub use list_kinds::{get_item_count, get_list_type_name};
pub use path_validation::is_safe_path;
pub use sort::CompactSortExt;
pub use validation::{css_safe_url, is_valid_http_url};

/// Generate a random alphanumeric ID (9 characters).
/// Used for poll options and other unique identifiers.
pub fn generate_option_id() -> String {
    use rand::Rng;
    const CHARSET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut rng = rand::thread_rng();
    (0..9)
        .map(|_| CHARSET[rng.gen_range(0..CHARSET.len())] as char)
        .collect()
}

/// Slugify a string for use as a d-tag or URL-safe identifier.
///
/// Converts to lowercase, replaces non-alphanumeric characters with hyphens,
/// and removes duplicate/leading/trailing hyphens. Unicode-aware: keeps
/// letters/digits from any script.
pub fn slugify(input: &str) -> String {
    input
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

/// Generate a recipe slug for d-tag identifier.
///
/// Only replaces spaces with hyphens, preserving other characters.
pub fn recipe_slug(input: &str) -> String {
    input.to_lowercase().replace(' ', "-")
}

#[cfg(test)]
mod slugify_tests {
    use super::slugify;

    #[test]
    fn test_slugify_ascii() {
        assert_eq!(slugify("Hello World"), "hello-world");
        assert_eq!(slugify("  Multiple   Spaces  "), "multiple-spaces");
        assert_eq!(slugify("Grandma's Pie!"), "grandma-s-pie");
    }

    #[test]
    fn test_slugify_unicode_preserved() {
        assert_eq!(slugify("料理コレクション"), "料理コレクション");
        assert_eq!(slugify("Матрёшка"), "матрёшка");
        assert_eq!(slugify("Café Ole"), "café-ole");
        assert_eq!(slugify("日本 旅行 2024"), "日本-旅行-2024");
    }

    #[test]
    fn test_slugify_symbols_only_is_empty() {
        assert_eq!(slugify("!@#$%"), "");
        assert_eq!(slugify("!!!"), "");
        assert_eq!(slugify(""), "");
    }
}
pub mod places;
