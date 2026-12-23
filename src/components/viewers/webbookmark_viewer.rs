//! Full-page view of a referenced NIP-B0 web bookmark (`kind 39701`).
use super::ViewerShell;
use crate::components::webbookmark_card::WebBookmarkCard;
use crate::components::webbookmark_modal::{BookmarkModalMode, WebBookmarkModal};
use crate::hooks::{use_viewer_event, ViewerEventRef};
use crate::routes::Route;
use crate::stores::webbookmarks;
use dioxus::prelude::*;
use nostr_sdk::prelude::Event as NostrEvent;

#[component]
pub fn WebBookmarkViewer(
    #[props(default)] naddr: Option<String>,
    #[props(default)] event_id: Option<String>,
) -> Element {
    let nav = use_navigator();
    let mut editing_event = use_signal(|| None::<NostrEvent>);
    let reference = naddr
        .map(ViewerEventRef::Naddr)
        .or_else(|| event_id.map(ViewerEventRef::EventId));
    let bm = use_viewer_event(reference, None);
    let ev_opt = bm.event.read().clone();
    let header_title = ev_opt
        .as_ref()
        .and_then(|ev| webbookmarks::get_title(ev).or_else(|| webbookmarks::get_url(ev)))
        .unwrap_or_else(|| "Web Bookmark".to_string());

    let content = ev_opt.map(|ev| {
        rsx! {
            div { class: "p-4 max-w-2xl mx-auto pb-mobile-shell sm:pb-safe-player",
                WebBookmarkCard {
                    event: ev,
                    on_edit: Some(EventHandler::new(move |e: NostrEvent| {
                        editing_event.set(Some(e));
                    })),
                    on_deleted: Some(EventHandler::new(move |_| {
                        nav.push(Route::WebBookmarks {});
                    })),
                    on_changed: Some(EventHandler::new(move |_| {
                        bm.refresh.call(());
                    })),
                    show_wot_cue: true,
                    show_report_banner: true,
                }
            }
            if let Some(edit_ev) = editing_event.read().clone() {
                WebBookmarkModal {
                    mode: BookmarkModalMode::Edit(edit_ev),
                    on_close: move |_| editing_event.set(None),
                    on_success: move |_| {
                        editing_event.set(None);
                        bm.refresh.call(());
                    },
                }
            }
        }
    });

    rsx! {
        ViewerShell {
            back_to: Route::WebBookmarks {},
            back_label: "Web Bookmarks".to_string(),
            title: header_title,
            what: "web bookmark".to_string(),
            not_found_picture: String::new(),
            on_retry: Some(bm.refresh),
            loading: bm.loading,
            error: bm.error,
            content,
        }
    }
}
