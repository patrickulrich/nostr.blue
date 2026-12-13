//! Web Bookmark Detail Page (NIP-B0, kind 39701)
//!
//! Full-page view of a referenced web bookmark. Reuses `WebBookmarkCard`
//! (read-only: `on_edit: None`) — the card already renders the URL, title,
//! description, image, and favorite/archived state.
use super::ViewerShell;
use crate::components::webbookmark_card::WebBookmarkCard;
use crate::routes::Route;
use crate::stores::nostr_client;
use dioxus::prelude::*;

/// Web bookmark detail page component.
#[component]
pub fn WebBookmarkViewer(naddr: String) -> Element {
    let mut event = use_signal(|| None::<nostr::event::Event>);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);

    use_effect(use_reactive(&naddr, move |addr| {
        if !*nostr_client::CLIENT_INITIALIZED.read() {
            return;
        }
        spawn(async move {
            loading.set(true);
            error.set(None);
            match crate::utils::nips::nip19::parse_naddr(&addr) {
                Ok(parsed) => {
                    match nostr_client::fetch_event_by_coordinate_with_relays(
                        parsed.kind,
                        parsed.pubkey.clone(),
                        parsed.identifier,
                        parsed.relay_hints,
                    )
                    .await
                    {
                        Ok(Some(e)) => {
                            event.set(Some(e));
                        }
                        Ok(None) => {
                            event.set(None);
                        }
                        Err(e) => {
                            error.set(Some(e));
                        }
                    }
                }
                Err(e) => {
                    error.set(Some(format!("Invalid bookmark address: {e}")));
                }
            }
            loading.set(false);
        });
    }));

    let content = event.read().clone().map(|ev| {
        rsx! {
            div { class: "p-4 pb-20",
                // Read-only view — editing stays in the /webbookmarks
                // management surface where the signer-gated actions live.
                WebBookmarkCard { event: ev, on_edit: None }
            }
        }
    });

    rsx! {
        ViewerShell {
            back_to: Route::WebBookmarks {},
            back_label: "Web Bookmarks".to_string(),
            title: "Web Bookmark".to_string(),
            what: "bookmark".to_string(),
            not_found_picture: "🔖".to_string(),
            loading,
            error,
            content,
        }
    }
}
