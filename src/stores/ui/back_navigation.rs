use dioxus::prelude::*;

/// Visual phase of the global `+` create launcher overlay.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CreateLauncherPhase {
    #[default]
    Closed,
    /// Raised 4 + 3 double-arc quick-create menu.
    Arc,
    /// Frosted orb-grid `More` sub-menu of curated secondary creators.
    More,
}

impl CreateLauncherPhase {
    pub const fn is_open(self) -> bool {
        !matches!(self, Self::Closed)
    }
}

/// Which viewport trigger opened the global create launcher (determines arc
/// anchor & direction).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CreateLauncherAnchor {
    #[default]
    PhoneCenter,
    TabletRail,
    DesktopSidebar,
}

pub use nostrblue_core::stores::ui::{CreateModalIntent, PENDING_CREATE_MODAL};

/// Whether `route` is the owning hub that consumes `intent`.
pub fn intent_matches_route(intent: CreateModalIntent, route: &crate::routes::Route) -> bool {
    match intent {
        CreateModalIntent::List => matches!(route, crate::routes::Route::Lists {}),
        #[cfg(feature = "places")]
        CreateModalIntent::Place => matches!(route, crate::routes::Route::PlacesHome {}),
        #[cfg(not(feature = "places"))]
        CreateModalIntent::Place => false,
        CreateModalIntent::Attestation => matches!(route, crate::routes::Route::Attestations { .. }),
        CreateModalIntent::WebBookmark => matches!(route, crate::routes::Route::WebBookmarks {}),
        CreateModalIntent::DirectMessage => matches!(route, crate::routes::Route::DMs {}),
    }
}

pub static MOBILE_SIDEBAR_OPEN: GlobalSignal<bool> = Signal::global(|| false);
pub static MOBILE_SIDEBAR_PAGE: GlobalSignal<usize> = Signal::global(|| 0);
pub static ALL_APPS_OPEN: GlobalSignal<bool> = Signal::global(|| false);
pub static ACCOUNT_SWITCHER_OPEN: GlobalSignal<bool> = Signal::global(|| false);
pub static ADD_ACCOUNT_MODAL_OPEN: GlobalSignal<bool> = Signal::global(|| false);
pub static CREATE_LAUNCHER_PHASE: GlobalSignal<CreateLauncherPhase> =
    Signal::global(CreateLauncherPhase::default);
pub static CREATE_LAUNCHER_ANCHOR: GlobalSignal<CreateLauncherAnchor> =
    Signal::global(CreateLauncherAnchor::default);
pub static CREATE_MENU_CUSTOMIZER_OPEN: GlobalSignal<bool> = Signal::global(|| false);
pub static SIDEBAR_CUSTOMIZER_OPEN: GlobalSignal<bool> = Signal::global(|| false);
pub static MOBILE_SEARCH_OPEN: GlobalSignal<bool> = Signal::global(|| false);
pub static STORY_VIEWER_OPEN: GlobalSignal<bool> = Signal::global(|| false);
pub static ADDRESS_WIDE_MODE: GlobalSignal<bool> = Signal::global(|| false);
pub static ADDRESS_FULL_VIEWPORT_MODE: GlobalSignal<bool> = Signal::global(|| false);
pub static ADDRESS_CUSTOM_HEADER_ACTIVE: GlobalSignal<bool> = Signal::global(|| false);
pub static PHOTOS_WIDE_MODE: GlobalSignal<bool> = Signal::global(|| false);
pub static PHOTO_COMMENTS_SHEET_OPEN: GlobalSignal<bool> = Signal::global(|| false);
pub use nostrblue_core::stores::ui::{VERTS_OVERLAY_OPEN, VIDEO_CUSTOM_HEADER_ACTIVE};
pub static CLOSE_FRIENDS_MODAL_OPEN: GlobalSignal<bool> = Signal::global(|| false);
/// Monotonic counter bumped when the user re-taps `Home` while already on
/// `Route::Home`, signalling the Home view to scroll smoothly to top and
/// reveal any buffered pending posts.
pub static HOME_SCROLL_TOP_NONCE: GlobalSignal<u64> = Signal::global(|| 0);

/// Trigger a Home scroll-to-top + pending-posts reveal pulse.
pub fn request_home_scroll_top() {
    HOME_SCROLL_TOP_NONCE.with_mut(|n| *n = n.wrapping_add(1));
}

/// Close the global `+` create launcher overlay.
pub fn close_create_launcher() {
    *CREATE_LAUNCHER_PHASE.write() = CreateLauncherPhase::Closed;
}

/// Toggle the global `+` create launcher from the given responsive trigger.
pub fn toggle_create_launcher(anchor: CreateLauncherAnchor) {
    let phase = *CREATE_LAUNCHER_PHASE.peek();
    if phase.is_open() {
        *CREATE_LAUNCHER_PHASE.write() = CreateLauncherPhase::Closed;
    } else {
        *ALL_APPS_OPEN.write() = false;
        *ACCOUNT_SWITCHER_OPEN.write() = false;
        *CREATE_LAUNCHER_ANCHOR.write() = anchor;
        *CREATE_LAUNCHER_PHASE.write() = CreateLauncherPhase::Arc;
    }
}

/// Close the Desktop/Tablet Quick Account Switcher popover.
pub fn close_account_switcher() {
    *ACCOUNT_SWITCHER_OPEN.write() = false;
}

/// Toggle the Desktop/Tablet Quick Account Switcher popover mutually exclusively
/// with All Apps and the `+` Create Launcher.
pub fn toggle_account_switcher() {
    let is_open = *ACCOUNT_SWITCHER_OPEN.peek();
    if is_open {
        *ACCOUNT_SWITCHER_OPEN.write() = false;
    } else {
        *ALL_APPS_OPEN.write() = false;
        *CREATE_LAUNCHER_PHASE.write() = CreateLauncherPhase::Closed;
        *ACCOUNT_SWITCHER_OPEN.write() = true;
    }
}

/// Open the in-place `Add Account` `LoginModal` from any switcher surface while
/// dismissing transient popovers/drawers cleanly without disturbing the session.
pub fn open_add_account_modal() {
    *ACCOUNT_SWITCHER_OPEN.write() = false;
    *ALL_APPS_OPEN.write() = false;
    *MOBILE_SIDEBAR_OPEN.write() = false;
    *CREATE_LAUNCHER_PHASE.write() = CreateLauncherPhase::Closed;
    *ADD_ACCOUNT_MODAL_OPEN.write() = true;
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActiveNoteBackContext {
    pub note_id: Option<String>,
    pub parent_note_ids: Vec<String>,
    pub is_voice_note: bool,
}

pub static ACTIVE_NOTE_BACK_CONTEXT: GlobalSignal<ActiveNoteBackContext> =
    Signal::global(ActiveNoteBackContext::default);

#[cfg(feature = "mobile_platform")]
pub async fn wait_for_platform_android_back_request(last_seen: u64) -> u64 {
    crate::platform::mobile::wait_for_android_back_request(last_seen).await
}

#[cfg_attr(not(feature = "mobile_platform"), allow(dead_code))]
pub fn platform_android_back_request_count() -> u64 {
    #[cfg(feature = "mobile_platform")]
    {
        crate::platform::mobile::android_back_request_count()
    }
    #[cfg(not(feature = "mobile_platform"))]
    {
        0
    }
}

#[cfg_attr(not(feature = "mobile_platform"), allow(dead_code))]
pub fn close_topmost_mobile_overlay() -> bool {
    if nostrblue_ui::overlay::request_close_topmost() {
        return true;
    }

    let lightbox_open = crate::stores::media::LIGHTBOX_STATE.peek().is_open;
    if lightbox_open {
        crate::stores::media::close_lightbox();
        return true;
    }

    #[cfg(feature = "ai_chat")]
    if crate::stores::ui::ai_chat_seed_store::ACTIVE_QUICK_AI_CONTEXT
        .peek()
        .is_some()
    {
        crate::stores::ui::ai_chat_seed_store::close_quick_ai();
        return true;
    }

    #[cfg(feature = "marketplace")]
    if *nostrblue_core::lifecycle::CART_DRAWER_OPEN.peek() {
        *nostrblue_core::lifecycle::CART_DRAWER_OPEN.write() = false;
        return true;
    }

    #[cfg(feature = "mostro")]
    if nostrblue_core::lifecycle::dismiss_topmost_mostro_overlay() {
        return true;
    }

    let story_open = *STORY_VIEWER_OPEN.peek();
    if story_open {
        *STORY_VIEWER_OPEN.write() = false;
        return true;
    }

    let close_friends_open = *CLOSE_FRIENDS_MODAL_OPEN.peek();
    if close_friends_open {
        *CLOSE_FRIENDS_MODAL_OPEN.write() = false;
        return true;
    }

    let photo_comments_open = *PHOTO_COMMENTS_SHEET_OPEN.peek();
    if photo_comments_open {
        *PHOTO_COMMENTS_SHEET_OPEN.write() = false;
        return true;
    }

    let verts_overlay_open = *VERTS_OVERLAY_OPEN.peek();
    if verts_overlay_open {
        *VERTS_OVERLAY_OPEN.write() = false;
        return true;
    }

    if crate::stores::music_player::dismiss_active_sheet() {
        return true;
    }

    let player_expanded = {
        let player = crate::stores::music_player::MUSIC_PLAYER.peek();
        player.is_visible
            && matches!(
                player.view_mode,
                crate::stores::music_player::PlayerViewMode::Expanded
            )
    };
    if player_expanded {
        crate::stores::music_player::set_view_mode(
            crate::stores::music_player::PlayerViewMode::Bar,
        );
        return true;
    }

    let create_menu_customizer_open = *CREATE_MENU_CUSTOMIZER_OPEN.peek();
    if create_menu_customizer_open {
        *CREATE_MENU_CUSTOMIZER_OPEN.write() = false;
        return true;
    }

    let sidebar_customizer_open = *SIDEBAR_CUSTOMIZER_OPEN.peek();
    if sidebar_customizer_open {
        *SIDEBAR_CUSTOMIZER_OPEN.write() = false;
        return true;
    }

    let account_switcher_open = *ACCOUNT_SWITCHER_OPEN.peek();
    if account_switcher_open {
        *ACCOUNT_SWITCHER_OPEN.write() = false;
        return true;
    }

    let all_apps_open = *ALL_APPS_OPEN.peek();
    if all_apps_open {
        *ALL_APPS_OPEN.write() = false;
        return true;
    }

    let mobile_search_open = *MOBILE_SEARCH_OPEN.peek();
    if mobile_search_open {
        *MOBILE_SEARCH_OPEN.write() = false;
        return true;
    }

    let mobile_sidebar_open = *MOBILE_SIDEBAR_OPEN.peek();
    if mobile_sidebar_open {
        let mobile_sidebar_page = *MOBILE_SIDEBAR_PAGE.peek();
        if mobile_sidebar_page > 0 {
            *MOBILE_SIDEBAR_PAGE.write() = 0;
        } else {
            *MOBILE_SIDEBAR_OPEN.write() = false;
        }
        return true;
    }

    let launcher_phase = *CREATE_LAUNCHER_PHASE.peek();
    match launcher_phase {
        CreateLauncherPhase::More => {
            *CREATE_LAUNCHER_PHASE.write() = CreateLauncherPhase::Arc;
            return true;
        }
        CreateLauncherPhase::Arc => {
            *CREATE_LAUNCHER_PHASE.write() = CreateLauncherPhase::Closed;
            return true;
        }
        CreateLauncherPhase::Closed => {}
    }

    false
}

pub fn set_active_note_back_context(
    note_id: String,
    parent_note_ids: Vec<String>,
    is_voice_note: bool,
) {
    *ACTIVE_NOTE_BACK_CONTEXT.write() = ActiveNoteBackContext {
        note_id: Some(note_id),
        parent_note_ids,
        is_voice_note,
    };
}

pub fn clear_active_note_back_context(note_id: &str) {
    let current = ACTIVE_NOTE_BACK_CONTEXT.read().clone();
    let note_matches = current.note_id.as_deref().is_some_and(|ctx_id| {
        crate::utils::nips::nip19::parse_event_id(ctx_id).map(|p| p.event_id)
            == crate::utils::nips::nip19::parse_event_id(note_id).map(|p| p.event_id)
    });
    if note_matches {
        *ACTIVE_NOTE_BACK_CONTEXT.write() = ActiveNoteBackContext::default();
    }
}
