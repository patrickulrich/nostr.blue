//! An author's picture.

use crate::components::ResilientImage;
use crate::utils::validation::is_valid_http_url;
use dioxus::prelude::*;

/// The first letter of `name` as an initial, or `?` for an empty name.
pub fn author_initial(name: &str) -> String {
    name.trim_start()
        .chars()
        .next()
        .map(|c| c.to_uppercase().collect::<String>())
        .unwrap_or_else(|| "?".to_string())
}

/// An author's picture — only an http(s) URL is loaded — or, when there
/// is none (or all Blossom/HTTP failover candidates fail), a disc with the
/// first letter of the name.
///
/// `class` is the disc's size and shape. `disc_class` is how the disc
/// without a picture looks; by default a blue-to-purple gradient with a
/// white bold letter.
#[component]
pub fn UserAvatar(
    #[props(default)]
    picture: Option<String>,
    name: String,
    #[props(default = "w-10 h-10 rounded-full".to_string())]
    class: String,
    #[props(default = "bg-gradient-to-br from-blue-400 to-purple-500 text-white font-bold".to_string())]
    disc_class: String,
    #[props(default = "Avatar".to_string())]
    alt: String,
    #[props(default)]
    author_pubkey: Option<String>,
) -> Element {
    let picture = picture.filter(|url| !url.trim().is_empty() && is_valid_http_url(url));
    let mut img_failed = use_signal(|| false);
    let mut prev_pic = use_signal(|| picture.clone());
    let pic_key = picture.clone();
    use_effect(use_reactive!(|pic_key| {
        if *prev_pic.peek() != pic_key {
            prev_pic.set(pic_key);
            img_failed.set(false);
        }
    }));

    match picture {
        Some(url) if !*img_failed.read() => rsx! {
            ResilientImage {
                url,
                alt,
                container_class: format!("{class} shrink-0"),
                class: "w-full h-full object-cover".to_string(),
                author_pubkey,
                reserve_aspect: false,
                on_all_failed: move |_| img_failed.set(true),
            }
        },
        _ => rsx! {
            div {
                class: "{class} flex items-center justify-center {disc_class}",
                "{author_initial(&name)}"
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_initial_is_the_first_letter_uppercased() {
        assert_eq!(author_initial("alice"), "A");
        assert_eq!(author_initial("  bob"), "B");
        assert_eq!(author_initial("épée"), "É");
        assert_eq!(author_initial(""), "?");
    }
}
