//! Persistent floating live-stream mini-player mounted in `routes/layout.rs`.
//!
//! Lets viewers pop out an active livestream or replay and continue browsing Home,
//! DMs, Marketplace, or `/videos/live` without interrupting playback.

use crate::components::icons::{MaximizeIcon, XIcon};
use crate::components::{LiveStreamPlayer, UserAvatar};
use crate::routes::Route;
use crate::stores::live_store::{self, LiveMiniPlayerStateStoreExt, LIVE_MINI_PLAYER};
use dioxus::prelude::*;

#[component]
pub fn LiveMiniPlayer() -> Element {
    let store = LIVE_MINI_PLAYER.resolve();
    let active = *store.active().read();
    if !active {
        return rsx! {};
    }

    let naddr = store.naddr().read().clone();
    let title = store.title().read().clone();
    let host_name = store.host_name().read().clone();
    let host_picture = store.host_picture().read().clone();
    let stream_url = store.stream_url().read().clone();
    let poster = store.poster().read().clone();
    let is_replay = *store.is_replay().read();
    let muted = *store.muted().read();

    if stream_url.is_empty() {
        return rsx! {};
    }

    rsx! {
        div {
            class: "fixed bottom-20 lg:bottom-5 right-4 z-40 w-72 sm:w-80 rounded-xl overflow-hidden bg-card border border-border shadow-2xl",
            role: "region",
            aria_label: "Live Stream Mini-Player",
            // Compact title bar
            div { class: "px-3 py-2 bg-card/95 border-b border-border flex items-center justify-between gap-2",
                Link {
                    to: Route::AddressViewer { address: naddr.clone() },
                    onclick: move |_| live_store::close_mini_player(),
                    class: "flex items-center gap-2 min-w-0 flex-1 group",
                    UserAvatar {
                        picture: host_picture,
                        name: host_name.clone(),
                        class: "w-6 h-6 rounded-full shrink-0".to_string(),
                    }
                    div { class: "min-w-0 flex-1",
                        div { class: "text-xs font-semibold truncate group-hover:text-primary transition flex items-center gap-1",
                            if !is_replay {
                                span { class: "w-1.5 h-1.5 rounded-full bg-red-500 animate-pulse shrink-0" }
                            }
                            span { class: "truncate", "{title}" }
                        }
                        div { class: "text-[11px] text-muted-foreground truncate", "{host_name}" }
                    }
                }
                div { class: "flex items-center gap-1 shrink-0",
                    Link {
                        to: Route::AddressViewer { address: naddr },
                        onclick: move |_| live_store::close_mini_player(),
                        class: "p-1 rounded hover:bg-accent text-muted-foreground hover:text-foreground transition",
                        title: "Return to full stream",
                        MaximizeIcon { class: "w-3.5 h-3.5".to_string() }
                    }
                    button {
                        r#type: "button",
                        class: "p-1 rounded hover:bg-accent text-muted-foreground hover:text-foreground transition",
                        title: "Close mini-player",
                        aria_label: "Close mini-player",
                        onclick: move |_| live_store::close_mini_player(),
                        XIcon { class: "w-4 h-4".to_string() }
                    }
                }
            }
            // Compact HLS video stage
            LiveStreamPlayer {
                stream_url,
                poster,
                autoplay: true,
                is_live: !is_replay,
                muted,
                compact: true,
            }
        }
    }
}
