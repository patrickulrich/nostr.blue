//! Following and unfollowing an author from a menu: whether the signed-in
//! account follows them, the one way to change it, and what the menu row
//! says while that is happening.

use crate::hooks::use_stale_guard;
use crate::stores::nostr_client::{self, HAS_SIGNER};
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};

/// Whether the account follows `pubkey`, and how to change that.
#[derive(Clone, Copy, PartialEq)]
pub struct FollowAction {
    pub is_following: ReadSignal<bool>,
    /// Whether the follow state is still being read.
    pub is_loading: ReadSignal<bool>,
    /// Whether a follow or an unfollow is under way.
    pub is_updating: ReadSignal<bool>,
    /// Follow the author, or unfollow when already following. A failure is
    /// reported through the toast.
    pub toggle: Callback<()>,
}

impl FollowAction {
    /// What the menu row says: `who` names the account's kind — "user",
    /// "author".
    pub fn label(&self, who: &str) -> String {
        if *self.is_loading.read() {
            "Loading...".to_string()
        } else if *self.is_updating.read() {
            if *self.is_following.read() {
                "Unfollowing...".to_string()
            } else {
                "Following...".to_string()
            }
        } else if *self.is_following.read() {
            format!("Unfollow {who}")
        } else {
            format!("Follow {who}")
        }
    }

    /// The row cannot be used while the state is being read or changed, or
    /// without a signer.
    pub fn disabled(&self) -> bool {
        *self.is_loading.read() || *self.is_updating.read() || !*HAS_SIGNER.read()
    }
}

/// The follow state of `pubkey` for the signed-in account. Without a signer
/// the account follows nobody and nothing can change.
pub fn use_follow_action(pubkey: String) -> FollowAction {
    let mut is_following = use_signal(|| false);
    let mut is_loading = use_signal(|| true);
    let mut is_updating = use_signal(|| false);
    let generation = use_stale_guard();

    use_effect(use_reactive(
        (&pubkey, &*HAS_SIGNER.read()),
        move |(pubkey, has_signer)| {
            let stamp = generation.bump();
            if !has_signer {
                is_following.set(false);
                is_loading.set(false);
                return;
            }
            is_loading.set(true);
            spawn(async move {
                let following = match nostr_client::is_following(pubkey).await {
                    Ok(following) => following,
                    Err(e) => {
                        log::warn!("Failed to check follow status: {}", e);
                        false
                    }
                };
                if generation.is_stale(stamp) {
                    return;
                }
                is_following.set(following);
                is_loading.set(false);
            });
        },
    ));

    let toggle = use_callback(move |_| {
        if !*HAS_SIGNER.read() {
            log::warn!("Cannot follow/unfollow user: No signer connected");
            return;
        }
        let currently_following = *is_following.read();
        let pubkey = pubkey.clone();
        let toast = consume_toast();
        is_updating.set(true);
        spawn(async move {
            let result = if currently_following {
                nostr_client::unfollow_user(pubkey.clone()).await
            } else {
                nostr_client::follow_user(pubkey.clone()).await
            };
            match result {
                Ok(_) => {
                    is_following.set(!currently_following);
                    log::info!(
                        "{} user: {}",
                        if currently_following { "Unfollowed" } else { "Followed" },
                        pubkey
                    );
                }
                Err(e) => {
                    let action = if currently_following { "unfollow" } else { "follow" };
                    log::error!("Failed to {} user: {}", action, e);
                    toast.error(
                        format!("Failed to {} user: {}", action, e),
                        ToastOptions::new(),
                    );
                }
            }
            is_updating.set(false);
        });
    });

    FollowAction {
        is_following: is_following.into(),
        is_loading: is_loading.into(),
        is_updating: is_updating.into(),
        toggle,
    }
}

/// The menu row that follows or unfollows the author: what it says and
/// whether it can be used come from the [`FollowAction`]. Clicking it
/// toggles the follow and closes the menu.
#[component]
pub fn FollowMenuItem(follow: FollowAction, who: &'static str, is_open: Signal<bool>) -> Element {
    rsx! {
        button {
            r#type: "button",
            class: crate::components::action_menu::MENU_ITEM_CLASS,
            "role": "menuitem",
            disabled: follow.disabled(),
            onclick: move |e: MouseEvent| {
                e.stop_propagation();
                follow.toggle.call(());
                is_open.set(false);
            },
            span { class: "text-sm", "{follow.label(who)}" }
        }
    }
}
