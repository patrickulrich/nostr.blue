//! Who made something, at the head of their card.

use crate::components::UserAvatar;
use crate::routes::Route;
use dioxus::prelude::*;

/// Who made something, at the head of their card: their picture and
/// their name, each leading to their profile and each keeping its click
/// from reaching the card; what the card says under the name; and, for a
/// card that has one, what stands at the right (a time, a badge).
#[derive(Props, Clone, PartialEq)]
pub struct AuthorHeaderProps {
    pub pubkey: String,
    pub name: String,
    #[props(default)]
    pub picture: Option<String>,
    /// The picture's size and shape.
    #[props(default = "w-8 h-8 rounded-full".to_string())]
    pub avatar_class: String,
    /// How the disc without a picture looks.
    #[props(default)]
    pub disc_class: String,
    #[props(default = "Avatar".to_string())]
    pub alt: String,
    #[props(default = "font-semibold text-sm hover:underline".to_string())]
    pub name_class: String,
    /// Optional inline badge rendered right beside the author's display name (e.g. `WotAuthorCue`).
    #[props(default)]
    pub badge: Option<Element>,
    /// A line under the name.
    #[props(default)]
    pub subtitle: Option<Element>,
    /// What stands at the right of the row.
    children: Element,
}

#[component]
pub fn AuthorHeader(props: AuthorHeaderProps) -> Element {
    let profile = Route::AddressViewer {
        address: crate::utils::nips::nip19_urls::profile_route_id(&props.pubkey),
    };
    rsx! {
        div { class: "flex items-center gap-3",
            div { class: "shrink-0",
                Link {
                    to: profile.clone(),
                    onclick: move |e: MouseEvent| e.stop_propagation(),
                    UserAvatar {
                        picture: props.picture.clone(),
                        name: props.name.clone(),
                        class: props.avatar_class.clone(),
                        disc_class: props.disc_class.clone(),
                        alt: props.alt.clone(),
                    }
                }
            }
            div { class: "flex-1 min-w-0",
                div { class: "flex items-center gap-1.5 min-w-0",
                    Link {
                        to: profile.clone(),
                        class: "{props.name_class}",
                        onclick: move |e: MouseEvent| e.stop_propagation(),
                        "{props.name}"
                    }
                    {props.badge}
                }
                {props.subtitle}
            }
            {props.children}
        }
    }
}
