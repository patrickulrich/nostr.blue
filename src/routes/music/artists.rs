use crate::components::icons::{ArrowLeftIcon, UsersIcon};
use crate::components::{artist_key, ArtistCard, ArtistCardSkeleton, CardLayout, PublishQueueIndicator};
use crate::routes::Route;
use crate::services::music_explore::{self, ExploreArtist};
use dioxus::prelude::*;

const PAGE_SIZE: usize = 48;

/// Full Artists browse page (Wavlake + Nostr + Podcasting 2.0).
#[component]
pub fn MusicArtists() -> Element {
    let mut artists = use_signal(Vec::<ExploreArtist>::new);
    let mut loading = use_signal(|| true);
    use_effect(move || {
        spawn(async move {
            artists.set(music_explore::fetch_explore_artists(PAGE_SIZE).await);
            loading.set(false);
        });
    });
    rsx! {
        div { class: "min-h-dynamic-screen pb-mobile-shell sm:pb-safe-player",
            div { class: "sticky top-0 pt-safe-top lg:pt-0 z-20 nb-audio-header border-b border-border",
                div { class: "max-w-5xl mx-auto px-4 h-[52px] flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2 min-w-0",
                        Link {
                            to: Route::MusicHome {},
                            aria_label: "Back to Music",
                            class: "p-2 -ml-1 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition shrink-0",
                            ArrowLeftIcon { class: "w-5 h-5".to_string() }
                        }
                        h1 { class: "text-base sm:text-lg font-bold nb-font-editorial text-foreground truncate", "All Artists" }
                    }
                    PublishQueueIndicator {}
                }
            }
            div { class: "max-w-5xl mx-auto p-4 space-y-6",
                if *loading.read() {
                    div { class: "grid grid-cols-2 sm:grid-cols-3 lg:grid-cols-6 gap-4",
                        for i in 0..12 {
                            ArtistCardSkeleton { key: "{i}", layout: CardLayout::Cover }
                        }
                    }
                } else if artists.read().is_empty() {
                    div { class: "flex flex-col items-center justify-center py-16 text-center gap-3",
                        div { class: "w-14 h-14 rounded-full nb-orb-surface flex items-center justify-center",
                            UsersIcon { class: "w-6 h-6 text-muted-foreground".to_string() }
                        }
                        p { class: "text-sm text-muted-foreground", "No artists found right now. Check back later." }
                    }
                } else {
                    div { class: "grid grid-cols-2 sm:grid-cols-3 lg:grid-cols-6 gap-4",
                        for artist in artists.read().iter() {
                            ArtistCard {
                                key: "{artist_key(artist)}",
                                artist: artist.clone(),
                                layout: CardLayout::Cover,
                            }
                        }
                    }
                }
            }
        }
    }
}
