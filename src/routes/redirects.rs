//! The routes that only send the visitor on. Each of these pages used to live
//! at its own path; the page now lives at `/:address` (`Route::AddressViewer`),
//! which reads the kind off the address. The old paths stay, so that links to
//! them keep working — as one entry each here, where they used to be a file.

use super::Route;
use crate::utils::nips::nip19_urls;
use dioxus::prelude::*;
use nostr_sdk::prelude::{Coordinate, ToBech32};

/// A route whose page is elsewhere. The body is the route it goes to. It
/// replaces the current history entry, so that Back does not land on a page
/// that only sends the visitor on again.
macro_rules! redirect {
    ($(
        $(#[$meta:meta])*
        fn $name:ident ($($arg:ident: $ty:ty),* $(,)?) -> Route $target:block
    )+) => {
        $(
            $(#[$meta])*
            #[component]
            pub fn $name($($arg: $ty),*) -> Element {
                // A parameter the target does not name is still part of the path.
                let _ = ($(&$arg,)*);
                let target: Route = $target;
                navigator().replace(target);
                rsx! {}
            }
        )+
    };
}

/// A profile as a route parameter names it: a NIP-19 profile id as it stands,
/// or a hex pubkey, encoded.
fn profile_address(pubkey: &str) -> String {
    if pubkey.starts_with("npub") || pubkey.starts_with("nprofile") {
        pubkey.to_string()
    } else {
        nip19_urls::profile_route_id(pubkey)
    }
}

redirect! {
    fn MapAlias(query: super::MapQuery) -> Route { Route::Maps { query } }
    // Articles and long-form notes.
    fn ArticleDetail(naddr: String) -> Route { Route::AddressViewer { address: naddr } }
    fn PublicationDetail(naddr: String) -> Route { Route::AddressViewer { address: naddr } }

    // An address that is a page of its own: badges, emoji packs, pin boards,
    // polls, radio stations, recipes, shop pages, playlists, podcasts, nests,
    // citations and repositories.
    fn BadgeDetail(naddr: String) -> Route { Route::AddressViewer { address: naddr } }
    fn PackDetail(naddr: String) -> Route { Route::AddressViewer { address: naddr } }
    fn PinBoardDetail(naddr: String) -> Route { Route::AddressViewer { address: naddr } }
    fn PollView(noteid: String) -> Route { Route::AddressViewer { address: noteid } }
    fn RadioStation(naddr: String) -> Route { Route::AddressViewer { address: naddr } }
    fn RecipeDetail(naddr: String) -> Route { Route::AddressViewer { address: naddr } }
    #[cfg(feature = "marketplace")]
    fn ShopCollection(naddr: String) -> Route { Route::AddressViewer { address: naddr } }
    #[cfg(feature = "marketplace")]
    fn ShopProductDetail(naddr: String) -> Route { Route::AddressViewer { address: naddr } }
    fn MusicPlaylistDetail(naddr: String) -> Route { Route::AddressViewer { address: naddr } }
    #[cfg(feature = "podcasts")]
    fn PodcastNostrDetail(naddr: String) -> Route { Route::AddressViewer { address: naddr } }
    #[cfg(feature = "nests")]
    fn NestDetail(naddr: String) -> Route { Route::AddressViewer { address: naddr } }
    fn CitationDetail(naddr: String) -> Route { Route::AddressViewer { address: naddr } }
    #[cfg(feature = "code_hosting")]
    fn CodeRepo(naddr: String) -> Route { Route::AddressViewer { address: naddr } }

    // A community by its `naddr`, or by its `kind:pubkey:d` coordinate.
    fn CommunityPage(naddr: String) -> Route {
        Route::AddressViewer {
            address: if naddr.starts_with("naddr1") {
                naddr
            } else if naddr.contains(':') {
                Coordinate::parse(&naddr)
                    .ok()
                    .and_then(|coordinate| coordinate.to_bech32().ok())
                    .unwrap_or(naddr)
            } else {
                naddr
            },
        }
    }

    // Notes by their id: photos, videos, and the issues, pulls, discussions
    // and snippets of a repository.
    fn PhotoDetail(photo_id: String) -> Route {
        Route::AddressViewer { address: nip19_urls::note_route_id(&photo_id, None) }
    }
    fn VideoDetail(video_id: String) -> Route {
        let clean = video_id.split('?').next().unwrap_or(&video_id).trim();
        let address = if clean.starts_with("naddr1")
            || clean.starts_with("nevent1")
            || clean.starts_with("note1")
        {
            clean.to_string()
        } else {
            nip19_urls::note_route_id(clean, None)
        };
        Route::AddressViewer { address }
    }
    #[cfg(feature = "code_hosting")]
    fn CodeIssueDetail(note_id: String) -> Route {
        Route::AddressViewer { address: nip19_urls::note_route_id(&note_id, None) }
    }
    #[cfg(feature = "code_hosting")]
    fn CodePullDetail(note_id: String) -> Route {
        Route::AddressViewer { address: nip19_urls::note_route_id(&note_id, None) }
    }
    #[cfg(feature = "code_hosting")]
    fn CodeDiscussionDetail(note_id: String) -> Route {
        Route::AddressViewer { address: nip19_urls::note_route_id(&note_id, None) }
    }
    #[cfg(feature = "code_hosting")]
    fn CodeSnippetDetail(note_id: String) -> Route {
        Route::AddressViewer { address: nip19_urls::note_route_id(&note_id, None) }
    }
    #[cfg(feature = "chess")]
    fn ChessPgnViewer(note_id: String) -> Route {
        Route::AddressViewer {
            address: nip19_urls::note_route_id_with_kind(
                &note_id,
                None,
                Some(nostr::event::Kind::Custom(64)),
            ),
        }
    }
    fn LiveStreamDetail(note_id: String) -> Route { Route::AddressViewer { address: note_id } }

    // A voice message. An id that is already `note` or `nevent` is kept as
    // it is.
    fn VoiceMessageDetail(voice_id: String) -> Route {
        Route::AddressViewer {
            address: if voice_id.starts_with("nevent") || voice_id.starts_with("note") {
                voice_id
            } else {
                nip19_urls::note_route_id(&voice_id, None)
            },
        }
    }

    // `/id/<address>`: the address at the root, where everything is read.
    fn Nip19Handler(identifier: String) -> Route { Route::AddressViewer { address: identifier } }

    // `/share-target`: fallback GET handler if the PWA share_target arrives
    // without Service Worker POST interception.
    fn ShareTargetFallback(
        title: Option<String>,
        text: Option<String>,
        url: Option<String>,
    ) -> Route {
        use nostrblue_core::stores::ui::resolve_router_query_param;
        use nostrblue_protocol::deep_links::encode_route_field_param;
        let paths = &["/share-target", "/share"];
        let title = resolve_router_query_param(paths, "title", title)
            .map(|s| encode_route_field_param(&s));
        let text = resolve_router_query_param(paths, "text", text)
            .map(|s| encode_route_field_param(&s));
        let url = resolve_router_query_param(paths, "url", url)
            .map(|s| encode_route_field_param(&s));
        Route::ShareIntake {
            id: None,
            title,
            text,
            url,
        }
    }

    // Profiles. (`/code/profile/:pubkey` mounts `CodeProfileViewer` directly;
    // `/wiki/author/:pubkey` redirects to `/wiki/:npub` -> `WikiAuthorViewer`.)
    fn Profile(pubkey: String) -> Route { Route::AddressViewer { address: profile_address(&pubkey) } }
    fn WikiAuthor(pubkey: String) -> Route { Route::WikiSlug { slug: profile_address(&pubkey), prefer: None } }

    // A note. `from_voice` only says where it was opened from; the address
    // viewer reads that context itself.
    fn Note(note_id: String, from_voice: Option<String>) -> Route {
        Route::AddressViewer { address: note_id }
    }

    // Legacy `/bible/*` and `/quran/*` paths — now unified under `/faith`.
    #[cfg(feature = "scripture")]
    fn BibleHome() -> Route {
        Route::FaithHome { tab: Some("bible".to_string()) }
    }
    #[cfg(feature = "scripture")]
    fn BibleChapter(
        translation: String,
        book: String,
        chapter: u32,
        verse: Option<u32>,
    ) -> Route {
        Route::FaithBibleChapter {
            translation,
            book,
            chapter,
            verse,
        }
    }
    #[cfg(feature = "scripture")]
    fn BibleSearch() -> Route {
        Route::FaithBibleSearch {}
    }
    #[cfg(feature = "scripture")]
    fn QuranHome() -> Route {
        Route::FaithHome { tab: Some("quran".to_string()) }
    }
    #[cfg(feature = "scripture")]
    fn QuranSearch() -> Route {
        Route::FaithQuranSearch {}
    }
    #[cfg(feature = "scripture")]
    fn QuranSurah(surah: u32, ayah: Option<u32>) -> Route {
        Route::FaithQuranSurah { surah, ayah }
    }

    // Legacy standalone wallet paths — now unified under `/wallet`.
    #[cfg(feature = "cashu")]
    fn CashuWallet() -> Route {
        Route::WalletHub {
            asset: Some("btc".to_string()),
            wallet: Some("cashu".to_string()),
            tab: None,
            uri: None,
        }
    }
    #[cfg(feature = "scruple")]
    fn ScrupleWallet(tab: Option<String>, uri: Option<String>) -> Route {
        use nostrblue_core::stores::ui::resolve_router_query_param;
        use nostrblue_protocol::deep_links::encode_route_field_param;
        let resolved_uri = resolve_router_query_param(&["/scruplewallet"], "uri", uri)
            .map(|s| encode_route_field_param(&s));
        Route::WalletHub {
            asset: Some("xsl".to_string()),
            wallet: None,
            tab,
            uri: resolved_uri,
        }
    }
    #[cfg(feature = "bch")]
    fn BchWallet(tab: Option<String>) -> Route {
        Route::WalletHub {
            asset: Some("bch".to_string()),
            wallet: None,
            tab,
            uri: None,
        }
    }
    #[cfg(feature = "spark")]
    fn SparkWallet(tab: Option<String>) -> Route {
        Route::WalletHub {
            asset: Some("btc".to_string()),
            wallet: Some("spark".to_string()),
            tab,
            uri: None,
        }
    }
}

/// Podcast Nostr episode route: preserves `?t={secs}` deep links by rendering
/// the episode viewer directly when a timestamp is present, while keeping the
/// canonical redirect to `Route::AddressViewer` for bare links.
#[cfg(feature = "podcasts")]
#[component]
pub fn PodcastNostrEpisodeDetail(naddr: String, t: Option<u64>) -> Element {
    let nav = navigator();
    if t.is_some() {
        rsx! { crate::routes::audio_split::PodcastEpisodeViewerLazy { naddr, t } }
    } else {
        nav.replace(Route::AddressViewer { address: naddr });
        rsx! {}
    }
}
