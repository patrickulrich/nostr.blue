//! Lifecycle helpers for [`super::NestViewer`].
//!
//! All long-lived joined audio loops (subscription reconcile, presence
//! heartbeat, promotion/demotion, 100ms speaking levels, real cliff detection,
//! 540s JWT refresh, network recovery, 3s ANNOUNCE discovery, Android FGS/PiP)
//! live in the root-mounted [`crate::components::nests::NestSessionHost`] so
//! navigating away from `NestViewer` never interrupts live audio.

use crate::stores::nest_room_store::{self, NestRoomStateStoreExt, NEST_ROOM};
use crate::stores::nostr_client;
use dioxus::prelude::*;

/// Mark the viewer as active on mount; on unmount, minimize into `NestMiniBar`
/// if joined (keeping MoQ audio alive!) or clean up temporary room relays when
/// leaving an unjoined room preview.
pub(super) fn use_nest_viewer_lifecycle() {
    use_hook(|| {
        nest_room_store::set_minimized(false);
    });

    use_drop(move || {
        let joined = *NEST_ROOM.resolve().is_joined().peek();
        if joined {
            nest_room_store::set_minimized(true);
            return;
        }
        // Only clean up temporary room relays if we weren't joined; joined
        // sessions keep room relays alive until explicit Leave/Close/Kick.
        let added = NEST_ROOM.resolve().pool_added_relays().peek().clone();
        if !added.is_empty() {
            nest_room_store::clear_pool_added_relays();
            if let Some(client) = nostr_client::get_client() {
                crate::platform::spawn::spawn_detached(async move {
                    crate::stores::relay::room_relays::cleanup_room_relays(&client, &added).await;
                });
            }
        }
    });
}
