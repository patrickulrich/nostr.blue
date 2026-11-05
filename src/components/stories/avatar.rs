//! Small author primitives for the stories rail and viewer: an avatar and
//! a display name, both fed by the shared profile cache (and queueing a
//! batched fetch when a profile is missing).

use crate::stores::profiles;
use dioxus::prelude::*;

/// Avatar of a pubkey: the profile picture when cached, else a gradient
/// with the initial. Re-renders when the profile cache changes.
#[component]
pub fn StoryAvatar(pubkey: String, #[props(default = 48)] size: u32) -> Element {
    let version = *profiles::PROFILE_CACHE_VERSION.read();
    let metadata = use_memo(use_reactive(
        (&version, &pubkey),
        |(version, pubkey): (u64, String)| {
            let _ = version; // reactive key only
            match profiles::get_profile(&pubkey) {
                Some(p) => {
                    if !profiles::metadata_has_identity(&p) {
                        profiles::queue_profile_request(pubkey);
                    }
                    Some(p)
                }
                None => {
                    profiles::queue_profile_request(pubkey);
                    None
                }
            }
        },
    ));
    let px = format!("{size}px");
    let font_px = format!("{}px", (f64::from(size) * 0.42).round());
    let initial = author_initial(&metadata.read().clone(), &pubkey);
    let picture = metadata
        .read()
        .clone()
        .and_then(|m| m.picture.clone())
        .filter(|u| u.starts_with("http"));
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
    let version = *profiles::PROFILE_CACHE_VERSION.read();
    let name = use_memo(use_reactive(
        (&version, &pubkey),
        |(version, pubkey): (u64, String)| {
            let _ = version;
            match profiles::get_profile(&pubkey) {
                Some(p) => {
                    profiles::display_name_or_name(&p).unwrap_or_else(|| short_key(&pubkey))
                }
                None => short_key(&pubkey),
            }
        },
    ));
    rsx! { span { {name.read().clone()} } }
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
