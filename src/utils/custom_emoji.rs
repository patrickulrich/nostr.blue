use crate::stores::emoji_store::{
    CustomEmojisStoreStoreExt, EmojiSetsStoreStoreExt, CUSTOM_EMOJIS, EMOJI_SETS,
};
use dioxus::prelude::*;
use nostr_sdk::prelude::*;
use std::sync::LazyLock;
use regex::Regex;
use std::collections::{HashMap, HashSet};

pub static CUSTOM_EMOJI_SHORTCODE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r":([A-Za-z0-9_-]+):").expect("custom emoji shortcode regex should compile")
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EmojiSelection {
    Native {
        emoji: String,
    },
    Custom {
        shortcode: String,
        url: String,
        pack_coordinate: Option<String>,
    },
}

impl EmojiSelection {
    pub fn insertion_text(&self) -> String {
        match self {
            Self::Native { emoji } => emoji.clone(),
            Self::Custom { shortcode, .. } => format!(":{shortcode}:"),
        }
    }
}

pub fn is_valid_shortcode(shortcode: &str) -> bool {
    !shortcode.is_empty()
        && shortcode
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

pub fn installed_custom_emoji_with_set() -> HashMap<String, (String, Option<Coordinate>)> {
    let custom_store = CUSTOM_EMOJIS.resolve();
    let custom_data = custom_store.data();
    let custom_list = custom_data.read();

    let sets_store = EMOJI_SETS.resolve();
    let sets_data = sets_store.data();
    let sets_list = sets_data.read();

    let mut map = HashMap::new();
    for emoji in custom_list.iter() {
        map.entry(emoji.shortcode.clone())
            .or_insert_with(|| (emoji.image_url.clone(), None));
    }
    for set in sets_list.iter() {
        let coord = PublicKey::parse(&set.author)
            .ok()
            .map(|pk| Coordinate::new(Kind::EmojiSet, pk).identifier(&set.identifier));
        for emoji in &set.emojis {
            // If an emoji came from an installed emoji set, prefer preserving
            // its NIP-30 4th-element `emoji_set` coordinate (`30030:<pk>:<d>`).
            match map.get_mut(&emoji.shortcode) {
                Some(entry) if entry.1.is_none() && coord.is_some() => {
                    entry.1 = coord.clone();
                }
                None => {
                    map.insert(emoji.shortcode.clone(), (emoji.image_url.clone(), coord.clone()));
                }
                _ => {}
            }
        }
    }
    map
}

pub fn build_custom_emoji_tags(content: &str) -> Vec<Tag> {
    let emoji_map = installed_custom_emoji_with_set();
    let mut seen = HashSet::new();
    let mut tags = Vec::new();

    for captures in CUSTOM_EMOJI_SHORTCODE_RE.captures_iter(content) {
        let Some(shortcode_match) = captures.get(1) else {
            continue;
        };

        let shortcode = shortcode_match.as_str();
        if !is_valid_shortcode(shortcode) || !seen.insert(shortcode.to_string()) {
            continue;
        }

        let Some((url_str, emoji_set)) = emoji_map.get(shortcode) else {
            continue;
        };

        let Ok(url) = Url::parse(url_str) else {
            log::warn!(
                "Skipping invalid custom emoji URL for shortcode {}: {}",
                shortcode,
                url_str
            );
            continue;
        };

        tags.push(Tag::from(Nip30Tag::Emoji {
            shortcode: shortcode.to_string(),
            image_url: url,
            emoji_set: emoji_set.clone(),
        }));
    }

    tags
}

pub fn render_custom_emoji_text(
    text: &str,
    emoji_map: &HashMap<String, String>,
    image_class: &str,
) -> Element {
    let mut nodes: Vec<Element> = Vec::new();
    let mut last_end = 0usize;

    for (match_index, captures) in CUSTOM_EMOJI_SHORTCODE_RE.captures_iter(text).enumerate() {
        let Some(full_match) = captures.get(0) else {
            continue;
        };
        let Some(shortcode_match) = captures.get(1) else {
            continue;
        };

        let shortcode = shortcode_match.as_str();
        let Some(url) = emoji_map.get(shortcode) else {
            continue;
        };

        if full_match.start() > last_end {
            let text_part = text[last_end..full_match.start()].to_string();
            nodes.push(rsx! { span { key: "text-{match_index}-{last_end}", "{text_part}" } });
        }

        let url_value = url.clone();
        let alt_text = format!(":{shortcode}:");
        let key = format!("emoji-{match_index}-{}", full_match.start());
        nodes.push(rsx! {
            img {
                key: "{key}",
                src: "{url_value}",
                alt: "{alt_text}",
                class: "{image_class}",
                loading: "lazy",
            }
        });

        last_end = full_match.end();
    }

    if nodes.is_empty() {
        return rsx! { span { "{text}" } };
    }

    if last_end < text.len() {
        let tail = text[last_end..].to_string();
        nodes.push(rsx! { span { key: "text-tail-{last_end}", "{tail}" } });
    }

    rsx! {
        Fragment {
            for node in nodes {
                {node}
            }
        }
    }
}
