use crate::routes::Route;
use crate::utils::nips::nip19_urls::note_route_id_with_kind;
use nostr::nips::nip19::ToBech32;
use nostr_sdk::prelude::*;

#[allow(unused_imports)]
pub use nostrblue_core::utils::route_for_kind::{
    content_label_for_event, content_label_for_kind, route_path_for_event, route_path_for_naddr,
    share_url_for_event,
};

pub fn route_for_naddr(
    kind: u16,
    naddr: String,
    pubkey: PublicKey,
    identifier: String,
) -> Option<Route> {
    route_path_for_naddr(kind, naddr.clone(), pubkey, identifier)
        .map(|_| Route::AddressViewer { address: naddr })
}

pub fn route_for_event(event: &Event) -> Route {
    let hex_id = event.id.to_hex();

    if event.kind.is_addressable()
        && let Some(coord) = event.coordinate()
        && let Ok(naddr) = coord.to_bech32()
    {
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
