//! An album in a list (a row) and on a shelf (a square cover).

use crate::components::icons::DiscIcon;
use crate::services::music_explore::ExploreAlbum;
use dioxus::prelude::*;

use super::CardLayout;

/// The key an album's card is listed under: where it is from, and its id
/// there.
pub fn album_key(album: &ExploreAlbum) -> String {
    match album {
        ExploreAlbum::Wavlake { id, .. } => format!("wl-{id}"),
        ExploreAlbum::Rss { feed_id, .. } => format!("rss-{feed_id}"),
    }
}

/// What an album's card shows, besides its shape.
#[derive(Clone, PartialEq)]
struct AlbumCardData {
    /// Where the card leads.
    route: crate::route_paths::RoutePath,
    /// The cover, when there is one.
    art_url: Option<String>,
    title: String,
    artist: String,
    /// An RSS feed, which is a podcast feed that carries music.
    is_feed: bool,
}

fn album_card_data(album: ExploreAlbum) -> AlbumCardData {
    match album {
        ExploreAlbum::Wavlake {
            id,
            title,
            art_url,
            artist,
        } => AlbumCardData {
            route: crate::route_paths::music_album(&(id)),
            art_url: (!art_url.is_empty()).then_some(art_url),
            title,
            artist,
            is_feed: false,
        },
        ExploreAlbum::Rss {
            feed_id,
            title,
            art_url,
            author,
        } => AlbumCardData {
            route: crate::route_paths::music_rss_album(feed_id),
            art_url,
            title,
            artist: author.unwrap_or_else(|| "Podcast feed".to_string()),
            is_feed: true,
        },
    }
}

/// An album: a Wavlake album, which leads to its album page, or an RSS
/// music feed, which leads to the feed's.
#[derive(Props, Clone, PartialEq)]
pub struct AlbumCardProps {
    pub album: ExploreAlbum,
    #[props(default)]
    pub layout: CardLayout,
}

#[component]
pub fn AlbumCard(props: AlbumCardProps) -> Element {
    let key = album_key(&props.album);
    let AlbumCardData {
        route,
        art_url,
        title,
        artist,
        is_feed,
    } = album_card_data(props.album.clone());
    match props.layout {
        CardLayout::Row => rsx! {
            Link {
                key: "{key}",
                to: route,
                class: "flex items-center gap-3 p-3 hover:bg-muted/50 rounded-lg transition group",
                div { class: "relative shrink-0",
                    if let Some(art_url) = art_url {
                        img {
                            src: "{art_url}",
                            alt: "{title}",
                            class: "w-14 h-14 rounded object-cover",
                            loading: "lazy",
                        }
                    } else {
                        div { class: "w-14 h-14 rounded bg-muted flex items-center justify-center",
                            DiscIcon { class: "w-6 h-6 text-muted-foreground".to_string() }
                        }
                    }
                }
                div { class: "flex-1 min-w-0",
                    div { class: "font-medium text-sm truncate", "{title}" }
                    div { class: "text-xs text-muted-foreground truncate", "{artist}" }
                }
            }
        },
        CardLayout::Cover => rsx! {
            Link {
                key: "{key}",
                to: route,
                class: "group block",
                div { class: "aspect-square rounded-lg overflow-hidden bg-muted relative",
                    if let Some(art_url) = art_url {
                        img {
                            src: "{art_url}",
                            alt: "{title}",
                            class: "w-full h-full object-cover group-hover:scale-105 transition-transform duration-300",
                            loading: "lazy",
                            referrerpolicy: "no-referrer",
                        }
                    } else {
                        div { class: "w-full h-full bg-gradient-to-br from-orange-500/20 to-red-500/20 flex items-center justify-center",
                            DiscIcon { class: "w-12 h-12 text-muted-foreground/50".to_string() }
                        }
                    }
                    if is_feed {
                        div { class: "absolute top-2 right-2 px-1.5 py-0.5 rounded-full text-[10px] font-bold bg-orange-500/20 text-orange-400",
                            title: "Podcasting 2.0",
                            "RSS"
                        }
                    }
                    div { class: "absolute inset-0 bg-black/40 opacity-0 group-hover:opacity-100 transition flex items-center justify-center",
                        div { class: "w-12 h-12 bg-primary rounded-full flex items-center justify-center shadow-lg",
                            crate::components::icons::PlayTriangleAltIcon { class: "w-6 h-6 text-primary-foreground ml-1".to_string() }
                        }
                    }
                }
                div { class: "mt-2",
                    h3 { class: "font-medium text-sm truncate group-hover:text-primary transition", "{title}" }
                    p { class: "text-xs text-muted-foreground truncate", "{artist}" }
                }
            }
        },
    }
}

/// Skeleton loader for an album card.
#[component]
pub fn AlbumCardSkeleton(#[props(default)] layout: CardLayout) -> Element {
    match layout {
        CardLayout::Row => rsx! {
            div { class: "flex items-center gap-3 p-3 rounded-lg animate-pulse",
                div { class: "w-14 h-14 bg-muted rounded shrink-0" }
                div { class: "flex-1 min-w-0 space-y-2",
                    div { class: "h-4 bg-muted rounded w-3/4" }
                    div { class: "h-3 bg-muted rounded w-1/2" }
                }
            }
        },
        CardLayout::Cover => rsx! {
            div { class: "animate-pulse",
                div { class: "aspect-square rounded-lg bg-muted" }
                div { class: "mt-2 space-y-1",
                    div { class: "h-4 bg-muted rounded w-3/4" }
                    div { class: "h-3 bg-muted rounded w-1/2" }
                }
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Wavlake album with no cover URL has no cover; a feed that names
    /// no author is shown as a podcast feed, and says it is one.
    #[test]
    fn an_album_without_a_cover_or_an_author_has_a_stand_in() {
        let bare = album_card_data(ExploreAlbum::Wavlake {
            id: "a1".to_string(),
            title: "Bare".to_string(),
            art_url: String::new(),
            artist: "Someone".to_string(),
        });
        assert!(bare.art_url.is_none());
        assert!(!bare.is_feed);
        assert_eq!(bare.artist, "Someone");

        let feed = album_card_data(ExploreAlbum::Rss {
            feed_id: 7,
            title: "Feed".to_string(),
            art_url: None,
            author: None,
        });
        assert!(feed.art_url.is_none());
        assert!(feed.is_feed);
        assert_eq!(feed.artist, "Podcast feed");
        assert_eq!(feed.route, crate::route_paths::music_rss_album(7));
    }

    /// The key carries the source, so a feed and an album with the same
    /// number do not share a card.
    #[test]
    fn keys_carry_the_source() {
        let wavlake = album_key(&ExploreAlbum::Wavlake {
            id: "7".to_string(),
            title: String::new(),
            art_url: String::new(),
            artist: String::new(),
        });
        let feed = album_key(&ExploreAlbum::Rss {
            feed_id: 7,
            title: String::new(),
            art_url: None,
            author: None,
        });
        assert_eq!(wavlake, "wl-7");
        assert_eq!(feed, "rss-7");
    }
}
