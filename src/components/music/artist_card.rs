//! An artist in a list (a row) and on a shelf (a round cover).

use crate::hooks::use_stale_guard::use_stale_guard;
use crate::routes::Route;
use crate::services::music_explore::ExploreArtist;
use crate::stores::profiles;
use dioxus::prelude::*;

use super::CardLayout;

/// What says where an artist is from: its title, its label and its colour.
type Badge = (&'static str, &'static str, &'static str);

/// The key an artist's card is listed under: where they are from, and
/// their id or name there.
pub fn artist_key(artist: &ExploreArtist) -> String {
    match artist {
        ExploreArtist::Wavlake { id, .. } => format!("wl-{id}"),
        ExploreArtist::Nostr { pubkey } => format!("nostr-{pubkey}"),
        ExploreArtist::Rss { name } => format!("rss-{name}"),
    }
}

/// What an artist's card shows, besides its shape. A Nostr artist's name
/// and picture are not among it: those are on the artist's profile, which
/// the card looks up.
#[derive(Clone, PartialEq)]
struct ArtistCardData {
    /// Where the card leads.
    route: Route,
    /// The name as the source gives it.
    name: Option<String>,
    /// The picture as the source gives it.
    art_url: Option<String>,
    badge: Option<Badge>,
    /// The line under the name in a list.
    subtitle: &'static str,
    /// The gradient behind the stand-in for a picture that is missing.
    stand_in: &'static str,
}

fn artist_card_data(artist: &ExploreArtist) -> ArtistCardData {
    match artist {
        ExploreArtist::Wavlake { id, name, art_url } => ArtistCardData {
            route: Route::MusicArtist {
                artist_id: id.clone(),
            },
            name: Some(name.clone()),
            art_url: (!art_url.is_empty()).then(|| art_url.clone()),
            badge: None,
            subtitle: "Artist",
            stand_in: "from-purple-500/20 to-pink-500/20",
        },
        ExploreArtist::Nostr { pubkey } => ArtistCardData {
            route: Route::MusicArtist {
                artist_id: pubkey.clone(),
            },
            name: None,
            art_url: None,
            badge: Some(("Nostr", "N", "bg-purple-500/20 text-purple-400")),
            subtitle: "Nostr Music Artist",
            stand_in: "from-purple-500/20 to-pink-500/20",
        },
        ExploreArtist::Rss { name } => ArtistCardData {
            route: Route::MusicRssArtist {
                artist: name.clone(),
            },
            name: Some(name.clone()),
            art_url: None,
            badge: Some((
                "Podcasting 2.0",
                "RSS",
                "bg-orange-500/20 text-orange-400",
            )),
            subtitle: "Artist",
            stand_in: "from-orange-500/20 to-red-500/20",
        },
    }
}

/// An artist: one on Wavlake, one on Nostr (whose profile is looked up
/// for the name and the picture), or the author of an RSS feed.
#[derive(Props, Clone, PartialEq)]
pub struct ArtistCardProps {
    pub artist: ExploreArtist,
    #[props(default)]
    pub layout: CardLayout,
}

#[component]
pub fn ArtistCard(props: ArtistCardProps) -> Element {
    // A Nostr artist's name and picture are on their profile. Hooks must
    // run unconditionally, so this is always set up and used for Nostr only.
    let nostr_pubkey = match &props.artist {
        ExploreArtist::Nostr { pubkey } => Some(pubkey.clone()),
        _ => None,
    };
    let mut display_name = use_signal(String::new);
    let mut avatar_url = use_signal(|| None::<String>);
    let lookup = use_stale_guard();
    use_effect(use_reactive((&nostr_pubkey,), move |(pubkey_opt,)| {
        display_name.set(String::new());
        avatar_url.set(None);
        let Some(pubkey) = pubkey_opt else {
            return;
        };
        let stamp = lookup.bump();
        spawn(async move {
            if let Ok(profile) = profiles::fetch_profile(pubkey).await {
                if !lookup.is_stale(stamp) {
                    display_name.set(profile.get_display_name());
                    avatar_url.set(profile.picture.clone().filter(|picture| !picture.is_empty()));
                }
            }
        });
    }));
    let key = artist_key(&props.artist);
    let ArtistCardData {
        route,
        name,
        art_url,
        badge,
        subtitle,
        stand_in,
    } = artist_card_data(&props.artist);
    let (name, art_url) = match &props.artist {
        // Until the profile has answered, the pubkey stands in for the name.
        ExploreArtist::Nostr { pubkey } => {
            let name = if display_name.read().is_empty() {
                crate::utils::format::truncate_pubkey(pubkey)
            } else {
                display_name.read().clone()
            };
            (name, (*avatar_url.read()).clone())
        }
        _ => (name.unwrap_or_default(), art_url),
    };
    match props.layout {
        CardLayout::Row => rsx! {
            Link {
                key: "{key}",
                to: route,
                class: "flex items-center gap-3 p-3 hover:bg-muted/50 rounded-lg transition group",
                div { class: "relative shrink-0",
                    if let Some(url) = art_url.clone() {
                        img {
                            src: "{url}",
                            alt: "{name}",
                            class: "w-14 h-14 rounded-full object-cover",
                            loading: "lazy",
                        }
                    } else {
                        div { class: "w-14 h-14 rounded-full bg-muted flex items-center justify-center",
                            crate::components::icons::UserIcon { class: "w-6 h-6 text-muted-foreground".to_string() }
                        }
                    }
                    if let Some((badge_title, label, badge_class)) = badge {
                        div { class: "absolute -top-1 -right-1 w-5 h-5 rounded-full flex items-center justify-center text-[10px] font-bold {badge_class}",
                            title: "{badge_title}",
                            "{label}"
                        }
                    }
                }
                div { class: "flex-1 min-w-0",
                    div { class: "font-medium text-sm truncate", "{name}" }
                    div { class: "text-xs text-muted-foreground truncate", "{subtitle}" }
                }
            }
        },
        CardLayout::Cover => rsx! {
            Link {
                key: "{key}",
                to: route,
                class: "group block text-center",
                div { class: "aspect-square rounded-full overflow-hidden bg-muted relative mx-auto max-w-[160px]",
                    if let Some(url) = art_url.clone() {
                        img {
                            src: "{url}",
                            alt: "{name}",
                            class: "w-full h-full object-cover group-hover:scale-105 transition-transform duration-300",
                            loading: "lazy",
                            referrerpolicy: "no-referrer",
                        }
                    } else {
                        div { class: "w-full h-full bg-gradient-to-br {stand_in} flex items-center justify-center",
                            crate::components::icons::UserIcon { class: "w-12 h-12 text-muted-foreground/50".to_string() }
                        }
                    }
                    if let Some((badge_title, label, badge_class)) = badge {
                        div { class: "absolute top-2 right-2 px-1.5 py-0.5 rounded-full text-[10px] font-bold {badge_class}",
                            title: "{badge_title}",
                            "{label}"
                        }
                    }
                }
                h3 { class: "mt-2 font-medium text-sm truncate group-hover:text-primary transition", "{name}" }
                p { class: "text-xs text-muted-foreground", "Artist" }
            }
        },
    }
}

/// Skeleton loader for an artist card.
#[component]
pub fn ArtistCardSkeleton(#[props(default)] layout: CardLayout) -> Element {
    match layout {
        CardLayout::Row => rsx! {
            div { class: "flex items-center gap-3 p-3 rounded-lg animate-pulse",
                div { class: "w-14 h-14 bg-muted rounded-full shrink-0" }
                div { class: "flex-1 min-w-0 space-y-2",
                    div { class: "h-4 bg-muted rounded w-3/4" }
                    div { class: "h-3 bg-muted rounded w-1/4" }
                }
            }
        },
        CardLayout::Cover => rsx! {
            div { class: "animate-pulse text-center",
                div { class: "aspect-square rounded-full bg-muted mx-auto max-w-[160px]" }
                div { class: "mt-2 h-4 bg-muted rounded w-3/4 mx-auto" }
                div { class: "mt-1 h-3 bg-muted rounded w-1/4 mx-auto" }
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only a Wavlake artist comes with a picture and no badge; a Nostr
    /// artist comes with neither name nor picture, which are looked up.
    #[test]
    fn what_each_source_brings() {
        let wavlake = artist_card_data(&ExploreArtist::Wavlake {
            id: "w1".to_string(),
            name: "W".to_string(),
            art_url: String::new(),
        });
        assert!(matches!(wavlake.route, Route::MusicArtist { .. }));
        assert_eq!(wavlake.name.as_deref(), Some("W"));
        assert!(wavlake.art_url.is_none());
        assert!(wavlake.badge.is_none());

        let nostr = artist_card_data(&ExploreArtist::Nostr {
            pubkey: "pk".to_string(),
        });
        assert!(nostr.name.is_none() && nostr.art_url.is_none());
        assert_eq!(nostr.badge.map(|badge| badge.1), Some("N"));

        let rss = artist_card_data(&ExploreArtist::Rss {
            name: "R".to_string(),
        });
        assert!(matches!(rss.route, Route::MusicRssArtist { .. }));
        assert_eq!(rss.badge.map(|badge| badge.1), Some("RSS"));
    }

    /// The key carries the source, so artists that share a name do not
    /// share a card.
    #[test]
    fn keys_carry_the_source() {
        let wavlake = artist_key(&ExploreArtist::Wavlake {
            id: "x".to_string(),
            name: String::new(),
            art_url: String::new(),
        });
        let rss = artist_key(&ExploreArtist::Rss {
            name: "x".to_string(),
        });
        assert_eq!(wavlake, "wl-x");
        assert_eq!(rss, "rss-x");
    }
}
