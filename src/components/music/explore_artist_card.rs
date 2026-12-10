use crate::components::icons::UserIcon;
use crate::routes::Route;
use crate::services::music_explore::ExploreArtist;
use crate::stores::profiles;
use dioxus::prelude::*;
use crate::hooks::use_stale_guard::use_stale_guard;

#[derive(Props, Clone, PartialEq)]
pub struct ExploreArtistCardProps {
    pub artist: ExploreArtist,
}

/// Vertical (round avatar) card for the Explore "Artists" row: a Wavlake
/// artist, a Nostr pubkey (its profile resolved on the way) or an RSS
/// author.
#[component]
pub fn ExploreArtistCard(props: ExploreArtistCardProps) -> Element {
    // Nostr pubkeys need async profile resolution for name/avatar. Hooks must
    // run unconditionally, so we always set this up and only use it for Nostr.
    let nostr_pubkey = match &props.artist {
        ExploreArtist::Nostr { pubkey } => Some(pubkey.clone()),
        _ => None,
    };
    let mut display_name = use_signal(String::new);
    let mut avatar_url = use_signal(|| None::<String>);
    let lookup_gen = use_stale_guard();
    use_effect(use_reactive((&nostr_pubkey,), move |(pubkey_opt,)| {
        display_name.set(String::new());
        avatar_url.set(None);
        let Some(pubkey) = pubkey_opt else { return };
        let gen = lookup_gen.bump();
        spawn(async move {
            if let Ok(profile) = profiles::fetch_profile(pubkey).await {
                if lookup_gen.current() == gen {
                    display_name.set(profile.get_display_name());
                    avatar_url.set(profile.picture.clone().filter(|p| !p.is_empty()));
                }
            }
        });
    }));
    // Where the card leads, what it shows, and the badge that says where the
    // artist is from (a stand-in for a picture that is orange for a feed,
    // purple otherwise).
    let (key, route, art_url, name, badge, stand_in) = match props.artist.clone() {
        ExploreArtist::Wavlake { id, name, art_url } => (
            format!("wl-{id}"),
            Route::MusicArtist { artist_id: id },
            (!art_url.is_empty()).then_some(art_url),
            name,
            None,
            "from-purple-500/20 to-pink-500/20",
        ),
        ExploreArtist::Nostr { pubkey } => {
            let name = if display_name.read().is_empty() {
                crate::utils::format::truncate_pubkey(&pubkey)
            } else {
                display_name.read().clone()
            };
            (
                format!("nostr-{pubkey}"),
                Route::MusicArtist { artist_id: pubkey },
                (*avatar_url.read()).clone(),
                name,
                Some(("Nostr", "N", "bg-purple-500/20 text-purple-400")),
                "from-purple-500/20 to-pink-500/20",
            )
        }
        ExploreArtist::Rss { name } => (
            format!("rss-{name}"),
            Route::MusicRssArtist { artist: name.clone() },
            None,
            name,
            Some(("Podcasting 2.0", "RSS", "bg-orange-500/20 text-orange-400")),
            "from-orange-500/20 to-red-500/20",
        ),
    };
    rsx! {
        Link {
            key: "{key}",
            to: route,
            class: "group block text-center",
            div { class: "aspect-square rounded-full overflow-hidden bg-muted relative mx-auto max-w-[160px]",
                if let Some(url) = art_url {
                    img {
                        src: "{url}",
                        alt: "{name}",
                        class: "w-full h-full object-cover group-hover:scale-105 transition-transform duration-300",
                        loading: "lazy",
                        referrerpolicy: "no-referrer",
                    }
                } else {
                    div { class: "w-full h-full bg-gradient-to-br {stand_in} flex items-center justify-center",
                        UserIcon { class: "w-12 h-12 text-muted-foreground/50" }
                    }
                }
                if let Some((title, label, badge_class)) = badge {
                    div { class: "absolute top-2 right-2 px-1.5 py-0.5 rounded-full text-[10px] font-bold {badge_class}",
                        title,
                        "{label}"
                    }
                }
            }
            h3 { class: "mt-2 font-medium text-sm truncate group-hover:text-primary transition", "{name}" }
            p { class: "text-xs text-muted-foreground", "Artist" }
        }
    }
}

#[component]
pub fn ExploreArtistCardSkeleton() -> Element {
    rsx! {
        div { class: "animate-pulse text-center",
            div { class: "aspect-square rounded-full bg-muted mx-auto max-w-[160px]" }
            div { class: "mt-2 h-4 bg-muted rounded w-3/4 mx-auto" }
            div { class: "mt-1 h-3 bg-muted rounded w-1/4 mx-auto" }
        }
    }
}
