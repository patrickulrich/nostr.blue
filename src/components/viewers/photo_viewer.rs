use crate::components::viewers::{CommentThreadSection, ViewerShell};
use crate::components::PhotoCard;
use crate::hooks::{use_comment_thread, use_mute_block_cache, use_viewer_event, ViewerEventRef};
use crate::routes::Route;
use dioxus::prelude::*;

#[component]
pub fn PhotoViewer(photo_id: String) -> Element {
    let viewer = use_viewer_event(Some(ViewerEventRef::EventId(photo_id)), None);
    let thread = use_comment_thread(use_memo(move || viewer.event.read().as_ref().map(|e| e.id)));
    let (cached_muted_posts, cached_blocked_users, cached_muted_words) = use_mute_block_cache();

    let content = viewer.event.read().clone().map(|event| {
        let root = event.clone();
        rsx! {
            PhotoCard { event, is_detail_view: true }
            CommentThreadSection {
                thread,
                root: root.clone(),
                reply_root: Some(root),
                cached_muted_posts: cached_muted_posts.read().clone(),
                cached_blocked_users: cached_blocked_users.read().clone(),
                cached_muted_words: cached_muted_words.read().clone(),
            }
        }
    });

    rsx! {
        ViewerShell {
            back_to: Route::Photos {},
            back_label: "Back".to_string(),
            title: "Photo".to_string(),
            max_width: "max-w-[600px]",
            what: "photo".to_string(),
            not_found_picture: "📷".to_string(),
            on_retry: Some(viewer.refresh),
            loading: viewer.loading,
            error: viewer.error,
            content,
        }
    }
}
