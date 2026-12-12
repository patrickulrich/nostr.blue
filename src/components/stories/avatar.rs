//! Small author primitives for the stories rail and viewer: an avatar and
//! a display name, both fed by the shared profile cache (and queueing a
//! batched fetch when a profile is missing).

use crate::stores::profiles;
use dioxus::prelude::*;

/// Avatar of a pubkey: the profile picture when cached, else a gradient
/// with the initial. Re-renders when the profile cache changes.
#[component]
pub fn StoryAvatar(pubkey: String, #[props(default = 48)] size: u32) -> Element {
    let metadata = crate::hooks::use_author_metadata(pubkey.clone());
    let px = format!("{size}px");
    let font_px = format!("{}px", (f64::from(size) * 0.42).round());
    let initial = author_initial(&metadata.read(), &pubkey);
    let picture = metadata
        .read()
        .as_ref()
        .and_then(|m| m.picture.clone())
        .filter(|u| crate::utils::validation::is_valid_http_url(u));
    rsx! {
        if let Some(url) = picture {
            img {
                class: "rounded-full object-cover bg-accent",
                style: "width:{px};height:{px};",
                src: "{url}",
                alt: "Avatar",
                loading: "lazy",
            }
        } else {
            div {
                class: "rounded-full bg-gradient-to-br from-blue-400 to-purple-500 \
                        flex items-center justify-center text-white font-bold \
                        select-none overflow-hidden",
                style: "width:{px};height:{px};font-size:{font_px};",
                {initial}
            }
        }
    }
}

/// Display name of a pubkey (display_name, name, else a short npub),
/// re-rendered when the profile cache changes.
#[component]
pub fn StoryAuthorName(pubkey: String) -> Element {
    let metadata = crate::hooks::use_author_metadata(pubkey.clone());
    let name = metadata
        .read()
        .as_ref()
        .and_then(profiles::display_name_or_name)
        .unwrap_or_else(|| short_key(&pubkey));
    rsx! { span { "{name}" } }
}

pub fn short_key(pubkey: &str) -> String {
    let len = pubkey.chars().count();
    if len > 12 {
        format!(
            "{}…{}",
            &pubkey[..6],
            &pubkey[len - 6..]
        )
    } else {
        pubkey.to_string()
    }
}

/// First letter of a profile's name, for the avatar fallback.
pub fn author_initial(
    metadata: &Option<nostr::nips::nip01::Metadata>,
    pubkey: &str,
) -> String {
    let name = metadata
        .as_ref()
        .and_then(|m| {
            m.display_name
                .as_ref()
                .or(m.name.as_ref())
                .filter(|s| !s.trim().is_empty())
        })
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| short_key(pubkey));
    name.chars()
        .next()
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_else(|| "?".to_string())
}
