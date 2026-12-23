//! Repository Header Component
//!
//! Displays the repository header with `UserAvatar`, `WotAuthorCue`, owner/repo breadcrumb, and visibility badge.
use crate::components::{icons, UserAvatar, WotAuthorCue};
use crate::routes::Route;
use crate::stores::profiles;
use crate::utils::format::format_npub_short;
use crate::utils::nip34::Repository;
use dioxus::prelude::*;

/// Repository header with icon, avatar, breadcrumb, WoT cue, and badge
#[component]
pub fn RepoHeader(
    repo: Repository,
    #[props(default = None)] owner_picture: Option<String>,
) -> Element {
    let pubkey_for_fetch = repo.pubkey.clone();
    use_effect(move || {
        profiles::queue_profile_request(pubkey_for_fetch.clone());
    });
    let owner_profile = profiles::get_cached_profile_tracked(&repo.pubkey);
    let owner_name = owner_profile
        .as_ref()
        .and_then(|p| p.resolved_name())
        .unwrap_or_else(|| format_npub_short(&repo.pubkey));
    let picture_url =
        owner_picture.or_else(|| owner_profile.as_ref().and_then(|p| p.picture.clone()));
    let display_name = repo.name.clone().unwrap_or_else(|| repo.id.clone());

    rsx! {
        div { class: "flex items-center gap-2 text-lg flex-wrap min-w-0",
            icons::BookClosedIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
            UserAvatar {
                picture: picture_url,
                name: owner_name.clone(),
                class: "w-5 h-5 rounded-full ring-2 ring-primary/60 shrink-0".to_string(),
                author_pubkey: Some(repo.pubkey.clone()),
            }
            Link {
                to: Route::AddressViewer {
                    address: crate::utils::nips::nip19_urls::profile_route_id(&repo.pubkey),
                },
                class: "text-primary hover:underline cursor-pointer truncate max-w-[180px]",
                "{owner_name}"
            }
            WotAuthorCue { author_pubkey: repo.pubkey.clone() }
            span { class: "text-muted-foreground", "/" }
            Link {
                to: Route::AddressViewer {
                    address: repo.naddr.clone(),
                },
                class: "text-primary hover:underline cursor-pointer font-semibold truncate",
                "{display_name}"
            }
            span { class: "ml-1 px-2 py-0.5 text-xs rounded-full border border-border text-muted-foreground shrink-0",
                "Public"
            }
        }
    }
}

/// Compact header for nested pages (tree, blob, commits, etc.)
#[component]
pub fn RepoHeaderCompact(
    repo: Repository,
    #[props(default = None)] current_path: Option<String>,
) -> Element {
    let pubkey_for_fetch = repo.pubkey.clone();
    use_effect(move || {
        profiles::queue_profile_request(pubkey_for_fetch.clone());
    });
    let owner_profile = profiles::get_cached_profile_tracked(&repo.pubkey);
    let owner_name = owner_profile
        .as_ref()
        .and_then(|p| p.resolved_name())
        .unwrap_or_else(|| format_npub_short(&repo.pubkey));
    let display_name = repo.name.clone().unwrap_or_else(|| repo.id.clone());

    rsx! {
        div { class: "flex items-center gap-1.5 text-sm flex-wrap min-w-0",
            Link {
                to: Route::AddressViewer {
                    address: crate::utils::nips::nip19_urls::profile_route_id(&repo.pubkey),
                },
                class: "text-primary hover:underline truncate max-w-[140px]",
                "{owner_name}"
            }
            span { class: "text-muted-foreground", "/" }
            Link {
                to: Route::AddressViewer {
                    address: repo.naddr.clone(),
                },
                class: "text-primary hover:underline font-medium truncate max-w-[180px]",
                "{display_name}"
            }
            if let Some(path) = current_path {
                if !path.is_empty() {
                    span { class: "text-muted-foreground", "/" }
                    {
                        let decoded_path = urlencoding::decode(&path)
                            .unwrap_or_else(|_| std::borrow::Cow::Borrowed(&path));
                        rsx! {
                            span { class: "text-muted-foreground truncate max-w-[200px]", "{decoded_path}" }
                        }
                    }
                }
            }
        }
    }
}
