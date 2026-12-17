use crate::routes::Route;
use crate::stores::ui::settings_store::get_canonical_external_origin;
use crate::utils::nips::nip19_urls::note_route_id_with_kind;
use nostr::nips::nip19::ToBech32;
use nostr_sdk::prelude::*;

pub fn route_for_naddr(
    kind: u16,
    naddr: String,
    _pubkey: PublicKey,
    _identifier: String,
) -> Option<Route> {
    match kind {
        30009 | 30023 | 30040 | 30054 | 30078 | 30311 | 30312 | 30313 | 30392..=30395 | 30402
        | 30405 | 30617 | 30818 | 31237 | 31871 | 31872 | 31873 | 31874 | 11871 | 31922 | 31923
        | 34139 | 34235 | 34236 | 36787 | 38383 | 39089 | 30067 | 34550 | 10154 | 30030 | 33401
        | 39701 => {
            Some(Route::AddressViewer { address: naddr })
        }
        // NIP-51 named lists (30000–30004): bookmark sets may be
        // playlist-shaped (t: playlist + a-tags to kind 36787), rendered by
        // the AddressViewer's BookmarkSet branch.
        30000..=30004 => Some(Route::AddressViewer { address: naddr }),
        _ => None,
    }
}

pub fn route_for_event(event: &Event) -> Route {
    let hex_id = event.id.to_hex();

    if event.kind.is_addressable()
        && let Some(coord) = event.coordinate()
            && let Ok(naddr) = coord.to_bech32() {
                return Route::AddressViewer { address: naddr };
            }

    Route::AddressViewer {
        address: note_route_id_with_kind(
            &hex_id,
            Some(&event.pubkey.to_hex()),
            Some(event.kind),
        ),
    }
}

pub fn share_url_for_event(event: &Event) -> String {
    let route = route_for_event(event);
    let mut url = format!("{}{}", get_canonical_external_origin(), route);
    if url.ends_with('?') {
        url.pop();
    }
    url
}

pub fn content_label_for_event(event: &Event) -> &'static str {
    let kind = event.kind.as_u16();
    // A recipe is a kind-30023 article with a cooking tag: the kind alone says "Article".
    if kind == 30023 && crate::utils::recipes::recipe::is_recipe_event(event) {
        return "Recipe";
    }
    content_label_for_kind(kind)
}

pub fn content_label_for_kind(kind: u16) -> &'static str {
    match kind {
        1 => "Note",
        6 => "Repost",
        7 => "Reaction",
        30..=33 => "Citation",
        20 => "Photo",
        21 | 22 | 34235 | 34236 => "Video",
        1222 | 1244 => "Voice Message",
        1068 | crate::utils::nips::zap_poll::KIND_ZAP_POLL => "Poll",
        1301 => "Workout",
        9802 => "Highlight",
        10133 => "Payment Targets",
        33401 => "Exercise Template",
        1621 => "Issue",
        1622 => "Pull Request",
        64 => "Chess Game",
        30009 => "Badge",
        30023 => "Article",
        30030 => "Emoji Pack",
        // NIP-51 named lists
        30000 => "People List",
        30001 => "Bookmark List",
        30002 => "Relay List",
        30003 => "Bookmark Set",
        30004 => "Curation Set",
        30040 | 30041 => "Publication",
        30067 => "Pinboard",
        54 => "Podcast Episode",
        30054 => "Podcast Episode",
        10154 => "Podcast",
        30078 => "Podcast",
        30311 => "Livestream",
        30402 => "Product",
        30405 => "Collection",
        30617 => "Repository",
        30818 => "Wiki",
        30817 => "Custom NIP",
        31237 => "Radio Station",
        31871 => "Attestation",
        31872 => "Attestation Request",
        31873 => "Attestor Recommendation",
        31874 => "Trusted Attestors",
        11871 => "Attestor Proficiency",
        30392..=30395 => "Trusted List",
        31922 | 31923 => "Event",
        34139 => "Playlist",
        31337 | 32267 => "Music",
        34550 => "Community",
        // NIP-B0 (name matches the SDK's kind table).
        39701 => "Web Bookmark",
        36787 => "Track",
        38383 => "P2P Order",
        37515 => "Place",
        _ => "Content",
    }
}



