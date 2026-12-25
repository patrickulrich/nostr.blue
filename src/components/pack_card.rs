//! Shared Starter Pack / Follow Pack card (`kind 39089`).
//!
//! Used on both `/packs` (`routes::packs::home`) and the Profile **Packs & Lists**
//! tab (`components::viewers::profile_viewer`).

use crate::components::icons::{LayersIcon, UsersIcon};
use crate::components::{NoteFollowReportBanner, WotAuthorCue};
use crate::routes::Route;
use crate::stores::packs_store::StarterPack;
use crate::stores::profiles;
use crate::utils::format::format_npub_short;
use crate::utils::time::format_relative_time;
use crate::utils::validation::is_valid_http_url;
use dioxus::prelude::*;

/// Shared card for a kind-39089 Follow Pack / Starter Pack.
#[component]
pub fn PackCard(pack: StarterPack, #[props(default = false)] show_wot_cue: bool) -> Element {
    let visibility = crate::stores::social::content_policy::use_event_visibility(pack.event.clone());
    if crate::stores::social::content_policy::is_hidden(&visibility.read()) {
        return rsx! {};
    }
    let naddr = pack.naddr.clone();
    let author_profile = profiles::get_profile_tracked(&pack.author_pubkey);
    let author_name = author_profile
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| format_npub_short(&pack.author_pubkey));
    let author_picture = author_profile.as_ref().and_then(|p| p.picture.clone());
    let member_count = pack.members.len();
    let created_ts = nostr::types::time::Timestamp::from(pack.created_at);

    rsx! {
        div { class: "bg-card border border-border rounded-2xl overflow-hidden hover:border-primary/50 transition flex flex-col",
            NoteFollowReportBanner { event_id: pack.event_id.clone() }
            Link {
                to: Route::PackDetail { naddr },
                class: "group block flex-1",

                // Cover image
                div { class: "h-32 bg-muted/70 overflow-hidden",
                    if let Some(ref img) = pack.image_url.as_ref().filter(|u| is_valid_http_url(u)) {
                        img {
                            src: "{img}",
                            alt: "{pack.name}",
                            class: "w-full h-full object-cover group-hover:scale-105 transition duration-200",
                        }
                    } else {
                        div { class: "w-full h-full flex items-center justify-center bg-gradient-to-br from-blue-500/10 via-primary/5 to-transparent",
                            div { class: "w-11 h-11 rounded-full nb-orb-surface flex items-center justify-center",
                                LayersIcon { class: "w-5 h-5 text-blue-500".to_string() }
                            }
                        }
                    }
                }

                div { class: "p-3.5 space-y-2.5",
                    div {
                        h3 { class: "font-semibold text-sm sm:text-base truncate group-hover:text-primary transition-colors",
                            "{pack.name}"
                        }
                        if let Some(ref desc) = pack.description {
                            p { class: "text-xs text-muted-foreground line-clamp-2 mt-0.5",
                                "{desc}"
                            }
                        }
                    }

                    // Author
                    div { class: "flex items-center gap-2 min-w-0",
                        if let Some(ref pic) = author_picture.as_ref().filter(|u| is_valid_http_url(u)) {
                            img {
                                src: "{pic}",
                                alt: "{author_name}",
                                class: "w-5 h-5 rounded-full object-cover shrink-0",
                            }
                        } else {
                            div { class: "w-5 h-5 rounded-full bg-primary/15 flex items-center justify-center shrink-0",
                                span { class: "text-[10px] font-bold text-primary",
                                    "{author_name.chars().next().unwrap_or('?').to_uppercase()}"
                                }
                            }
                        }
                        span { class: "text-xs text-muted-foreground truncate", "{author_name}" }
                        if show_wot_cue {
                            WotAuthorCue { author_pubkey: pack.author_pubkey.clone() }
                        }
                    }

                    // Member avatars preview
                    if !pack.members.is_empty() {
                        div { class: "flex items-center",
                            div { class: "flex -space-x-2",
                                for member in pack.members.iter().take(5) {
                                    PackMemberAvatar {
                                        key: "{member.pubkey}",
                                        pubkey: member.pubkey.clone(),
                                    }
                                }
                            }
                            if member_count > 5 {
                                span { class: "ml-2 text-xs text-muted-foreground",
                                    "+{member_count - 5}"
                                }
                            }
                        }
                    }

                    // Footer
                    div { class: "flex items-center gap-1.5 text-xs text-muted-foreground pt-0.5",
                        UsersIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                        span { "{member_count} people · {format_relative_time(created_ts)}" }
                    }
                }
            }
        }
    }
}

/// Small reactive member avatar for pack card preview.
#[component]
fn PackMemberAvatar(pubkey: String) -> Element {
    let profile = profiles::get_profile_tracked(&pubkey);
    let picture = profile
        .as_ref()
        .and_then(|p| p.picture.clone())
        .filter(|u| is_valid_http_url(u));
    let name = profile
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_default();

    rsx! {
        if let Some(pic) = picture {
            img {
                src: "{pic}",
                alt: "{name}",
                class: "w-7 h-7 rounded-full object-cover border-2 border-card",
            }
        } else {
            div { class: "w-7 h-7 rounded-full border-2 border-card bg-muted flex items-center justify-center",
                span { class: "text-[11px] font-medium text-muted-foreground",
                    "{name.chars().next().unwrap_or('?').to_uppercase()}"
                }
            }
        }
    }
}

/// Loading skeleton matching [`PackCard`].
#[component]
pub fn PackCardSkeleton() -> Element {
    rsx! {
        div { class: "bg-card border border-border rounded-xl overflow-hidden animate-pulse",
            div { class: "h-32 bg-muted" }
            div { class: "p-3.5 space-y-2.5",
                div { class: "h-4 bg-muted rounded w-3/4" }
                div { class: "flex items-center gap-2",
                    div { class: "w-5 h-5 rounded-full bg-muted" }
                    div { class: "h-3.5 bg-muted rounded w-1/2" }
                }
                div { class: "flex -space-x-2",
                    for _ in 0..4 {
                        div { class: "w-7 h-7 rounded-full bg-muted border-2 border-card" }
                    }
                }
                div { class: "h-3 bg-muted rounded w-1/3" }
            }
        }
    }
}
