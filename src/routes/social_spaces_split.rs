//! Social Spaces vertical (NIP-28 Chats, NIP-72 Communities, NIP-29 Groups, Topics)
//! route wrappers and coarse `wasm-split` boundary.
//!
//! All `/chats/*`, `/communities/*`, `/groups/*`, `/topics/*` routes,
//! `CommunityViewer`, and `GroupQueryPort` dispatch through a single
//! `SOCIAL_SPACES_LOADER` split module (`module = "social_spaces"`).

use std::sync::Once;

use dioxus::prelude::*;
use nostr::event::Event as NostrEvent;
use nostr::nips::nip19::ToBech32;
use nostrblue_core::lifecycle;

use crate::components::lazy_vertical::LazyVerticalBoundary;

static SOCIAL_SPACES_CHUNK_INIT: Once = Once::new();

fn ensure_social_spaces_chunk_initialized() {
    SOCIAL_SPACES_CHUNK_INIT.call_once(|| {
        nostrblue_social_spaces::init();
        lifecycle::register_vertical_prefs_adapter(
            "groups_prefs",
            lifecycle::VerticalPrefsAdapter {
                apply_json: |val| {
                    if let Ok(prefs) = serde_json::from_value::<
                        nostrblue_social_spaces::stores::group_store::GroupsPrefsData,
                    >(val)
                    {
                        nostrblue_social_spaces::stores::group_store::apply_groups_prefs(&prefs);
                    }
                },
                snapshot_json: || {
                    nostrblue_social_spaces::stores::group_store::snapshot_groups_prefs()
                        .and_then(|p| serde_json::to_value(p).ok())
                },
            },
        );
        lifecycle::register_vertical_signal_reset_hook(|| {
            nostrblue_social_spaces::stores::pinned_communities::reset_pinned_communities();
            nostrblue_social_spaces::stores::channel_store::reset_account_state();
            nostrblue_social_spaces::stores::group_store::reset_account_state();
            nostrblue_social_spaces::stores::community_store::reset_account_state();
            nostrblue_social_spaces::stores::topic_store::reset_account_state();
        });
    });
}

#[cfg(test)]
pub fn ensure_social_spaces_chunk_initialized_for_test() {
    ensure_social_spaces_chunk_initialized();
}

#[derive(Clone, PartialEq)]
pub enum SocialSpacesChunkArgs {
    EnsureInit,
    Chats,
    ChatNew,
    ChatDetail { channel_id: String },
    ChatWorkspaceEmbedded { channel_id: String },
    Communities,
    CommunityNew { naddr: Option<String> },
    CommunityPostDetail { naddr: String, event_id: String },
    Groups,
    GroupNew { relay: Option<String>, parent: Option<String> },
    GroupDetail { encoded_relay: String, group_id: String, invite: Option<String> },
    GroupWorkspaceEmbedded { relay_url: String, group_id: String },
    TopicsHome,
    TopicsPopular,
    TopicsBrowse,
    TopicNewPost,
    TopicCreate,
    TopicSearch,
    TopicDiscover,
    TopicFeed { topic: String },
    TopicPostDetail { topic: String, post_id: String },
    CommunityViewer { naddr: String },
    TopicSidebar { current_topic: Option<String> },
    TopicBadge { topic: String },
    CommunityEmbedEvent { event: Box<NostrEvent> },
    CommunityEmbedByNaddr { naddr: String },
}

fn render_social_spaces_chunk(args: SocialSpacesChunkArgs) -> Element {
    ensure_social_spaces_chunk_initialized();
    match args {
        SocialSpacesChunkArgs::EnsureInit => rsx! {},
        SocialSpacesChunkArgs::Chats => rsx! { nostrblue_social_spaces::routes::chats::Chats {} },
        SocialSpacesChunkArgs::ChatNew => {
            rsx! { nostrblue_social_spaces::routes::chats::ChatNew {} }
        }
        SocialSpacesChunkArgs::ChatDetail { channel_id } => {
            rsx! { nostrblue_social_spaces::routes::chats::ChatDetail { channel_id } }
        }
        SocialSpacesChunkArgs::ChatWorkspaceEmbedded { channel_id } => {
            rsx! { nostrblue_social_spaces::routes::chats::ChatWorkspace { channel_id, embedded: true } }
        }
        SocialSpacesChunkArgs::Communities => {
            rsx! { nostrblue_social_spaces::routes::community::Communities {} }
        }
        SocialSpacesChunkArgs::CommunityNew { naddr } => {
            rsx! { nostrblue_social_spaces::routes::community::CommunityNew { naddr } }
        }
        SocialSpacesChunkArgs::CommunityPostDetail { naddr, event_id } => {
            rsx! { nostrblue_social_spaces::routes::community::CommunityPostDetail { naddr, event_id } }
        }
        SocialSpacesChunkArgs::Groups => {
            rsx! { nostrblue_social_spaces::routes::groups::Groups {} }
        }
        SocialSpacesChunkArgs::GroupNew { relay, parent } => {
            rsx! { nostrblue_social_spaces::routes::groups::GroupNew { relay, parent } }
        }
        SocialSpacesChunkArgs::GroupDetail {
            encoded_relay,
            group_id,
            invite,
        } => {
            rsx! { nostrblue_social_spaces::routes::groups::GroupDetail { encoded_relay, group_id, invite } }
        }
        SocialSpacesChunkArgs::GroupWorkspaceEmbedded {
            relay_url,
            group_id,
        } => {
            let scope_key = format!("{relay_url}|{group_id}");
            rsx! {
                for (scope_key, relay_url, group_id) in std::iter::once((scope_key, relay_url, group_id)) {
                    nostrblue_social_spaces::routes::groups::GroupWorkspace {
                        key: "{scope_key}",
                        relay_url,
                        group_id,
                        invite: None,
                        embedded: true,
                    }
                }
            }
        }
        SocialSpacesChunkArgs::TopicsHome => {
            rsx! { nostrblue_social_spaces::routes::topics::TopicsHome {} }
        }
        SocialSpacesChunkArgs::TopicsPopular => {
            rsx! { nostrblue_social_spaces::routes::topics::TopicsPopular {} }
        }
        SocialSpacesChunkArgs::TopicsBrowse => {
            rsx! { nostrblue_social_spaces::routes::topics::TopicsBrowse {} }
        }
        SocialSpacesChunkArgs::TopicNewPost => {
            rsx! { nostrblue_social_spaces::routes::topics::TopicNewPost {} }
        }
        SocialSpacesChunkArgs::TopicCreate => {
            rsx! { nostrblue_social_spaces::routes::topics::TopicCreate {} }
        }
        SocialSpacesChunkArgs::TopicSearch => {
            rsx! { nostrblue_social_spaces::routes::topics::TopicSearch {} }
        }
        SocialSpacesChunkArgs::TopicDiscover => {
            rsx! { nostrblue_social_spaces::routes::topics::TopicDiscover {} }
        }
        SocialSpacesChunkArgs::TopicFeed { topic } => {
            rsx! { nostrblue_social_spaces::routes::topics::TopicFeed { topic } }
        }
        SocialSpacesChunkArgs::TopicPostDetail { topic, post_id } => {
            rsx! { nostrblue_social_spaces::routes::topics::TopicPostDetail { topic, post_id } }
        }
        SocialSpacesChunkArgs::CommunityViewer { naddr } => {
            rsx! { nostrblue_social_spaces::components::viewers::community_viewer::CommunityViewer { naddr } }
        }
        SocialSpacesChunkArgs::TopicSidebar { current_topic } => {
            rsx! { nostrblue_social_spaces::components::topic::TopicSidebar { current_topic } }
        }
        SocialSpacesChunkArgs::TopicBadge { topic } => {
            rsx! { nostrblue_social_spaces::components::topic::TopicBadge { topic } }
        }
        SocialSpacesChunkArgs::CommunityEmbedEvent { event } => {
            if let Some(community) =
                nostrblue_social_spaces::stores::community_store::parse_community_event(&event)
            {
                rsx! {
                    nostrblue_social_spaces::components::community::CommunityEmbedCard { community }
                }
            } else {
                rsx! {}
            }
        }
        SocialSpacesChunkArgs::CommunityEmbedByNaddr { naddr } => {
            rsx! { CommunityEmbedByNaddrInner { id: naddr } }
        }
    }
}

#[component]
fn CommunityEmbedByNaddrInner(id: String) -> Element {
    let naddr = if id.starts_with("naddr1") {
        id.clone()
    } else {
        nostr_sdk::prelude::Coordinate::parse(&id)
            .ok()
            .and_then(|c| c.to_bech32().ok())
            .unwrap_or_else(|| id.clone())
    };
    let is_valid = naddr.starts_with("naddr1");
    let cached = if is_valid {
        nostrblue_social_spaces::stores::community_store::get_cached_community_by_naddr(&naddr)
    } else {
        None
    };
    let mut community_state = use_signal(move || cached.clone());
    let mut fetched_once = use_signal(move || community_state.peek().is_some());
    let naddr_eff = naddr.clone();
    let client_ready = *crate::stores::nostr_client::CLIENT_INITIALIZED.read();

    use_effect(use_reactive((&naddr_eff, &client_ready), move |(addr, ready)| {
        if !ready || !addr.starts_with("naddr1") || *fetched_once.peek() {
            return;
        }
        fetched_once.set(true);
        spawn(async move {
            if let Ok(Some(comm)) =
                nostrblue_social_spaces::stores::community_store::fetch_community_by_naddr(&addr)
                    .await
            {
                community_state.set(Some(comm));
            }
        });
    }));

    if let Some(comm) = community_state.read().clone() {
        return rsx! {
            nostrblue_social_spaces::components::community::CommunityEmbedCard { community: comm }
        };
    }

    rsx! {
        div { class: "my-2", onclick: move |e: MouseEvent| e.stop_propagation(),
            if is_valid {
                Link {
                    to: crate::routes::Route::CommunityPage {
                        naddr: naddr.clone(),
                    },
                    class: "inline-flex items-center gap-2 px-3 py-2 bg-primary/12 text-primary rounded-xl hover:bg-primary/18 transition text-sm font-medium",
                    crate::components::icons::UsersIcon { class: "w-4 h-4" }
                    "View Community"
                }
            } else {
                span { class: "inline-flex items-center gap-2 px-3 py-2 bg-muted text-muted-foreground rounded-xl text-sm",
                    crate::components::icons::UsersIcon { class: "w-4 h-4" }
                    "Invalid Community"
                }
            }
        }
    }
}

crate::define_vertical_loader!(
    pub static SOCIAL_SPACES_LOADER: SocialSpacesChunkArgs,
    module = "social_spaces",
    entry = render_social_spaces_chunk
);

/// Ensure the `social_spaces` split chunk is loaded and has registered `GroupQueryPort`.
pub async fn ensure_social_spaces_loaded() -> bool {
    if !SOCIAL_SPACES_LOADER.load().await {
        return false;
    }
    let _ = SOCIAL_SPACES_LOADER.try_call(SocialSpacesChunkArgs::EnsureInit);
    true
}

#[component]
pub fn Chats() -> Element {
    rsx! { LazyVerticalBoundary { loader: SOCIAL_SPACES_LOADER, args: SocialSpacesChunkArgs::Chats, label: "Chats".to_string() } }
}
#[component]
pub fn ChatNew() -> Element {
    rsx! { LazyVerticalBoundary { loader: SOCIAL_SPACES_LOADER, args: SocialSpacesChunkArgs::ChatNew, label: "New Chat".to_string() } }
}
#[component]
pub fn ChatDetail(channel_id: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: SOCIAL_SPACES_LOADER, args: SocialSpacesChunkArgs::ChatDetail { channel_id }, label: "Chat".to_string() } }
}
#[component]
pub fn Communities() -> Element {
    rsx! { LazyVerticalBoundary { loader: SOCIAL_SPACES_LOADER, args: SocialSpacesChunkArgs::Communities, label: "Communities".to_string() } }
}
#[component]
pub fn CommunityNew(#[props(default)] naddr: Option<String>) -> Element {
    rsx! { LazyVerticalBoundary { loader: SOCIAL_SPACES_LOADER, args: SocialSpacesChunkArgs::CommunityNew { naddr }, label: "New Community".to_string() } }
}
#[component]
pub fn CommunityPostDetail(naddr: String, event_id: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: SOCIAL_SPACES_LOADER, args: SocialSpacesChunkArgs::CommunityPostDetail { naddr, event_id }, label: "Community Post".to_string() } }
}
#[component]
pub fn Groups() -> Element {
    rsx! { LazyVerticalBoundary { loader: SOCIAL_SPACES_LOADER, args: SocialSpacesChunkArgs::Groups, label: "Groups".to_string() } }
}
#[component]
pub fn GroupNew(relay: Option<String>, parent: Option<String>) -> Element {
    rsx! { LazyVerticalBoundary { loader: SOCIAL_SPACES_LOADER, args: SocialSpacesChunkArgs::GroupNew { relay, parent }, label: "New Group".to_string() } }
}
#[component]
pub fn GroupDetail(
    encoded_relay: String,
    group_id: String,
    invite: Option<String>,
) -> Element {
    rsx! { LazyVerticalBoundary { loader: SOCIAL_SPACES_LOADER, args: SocialSpacesChunkArgs::GroupDetail { encoded_relay, group_id, invite }, label: "Group".to_string() } }
}
#[component]
pub fn TopicsHome() -> Element {
    rsx! { LazyVerticalBoundary { loader: SOCIAL_SPACES_LOADER, args: SocialSpacesChunkArgs::TopicsHome, label: "Topics".to_string() } }
}
#[component]
pub fn TopicsPopular() -> Element {
    rsx! { LazyVerticalBoundary { loader: SOCIAL_SPACES_LOADER, args: SocialSpacesChunkArgs::TopicsPopular, label: "Popular Topics".to_string() } }
}
#[component]
pub fn TopicsBrowse() -> Element {
    rsx! { LazyVerticalBoundary { loader: SOCIAL_SPACES_LOADER, args: SocialSpacesChunkArgs::TopicsBrowse, label: "Browse Topics".to_string() } }
}
#[component]
pub fn TopicNewPost() -> Element {
    rsx! { LazyVerticalBoundary { loader: SOCIAL_SPACES_LOADER, args: SocialSpacesChunkArgs::TopicNewPost, label: "New Topic Post".to_string() } }
}
#[component]
pub fn TopicCreate() -> Element {
    rsx! { LazyVerticalBoundary { loader: SOCIAL_SPACES_LOADER, args: SocialSpacesChunkArgs::TopicCreate, label: "Create Topic".to_string() } }
}
#[component]
pub fn TopicSearch() -> Element {
    rsx! { LazyVerticalBoundary { loader: SOCIAL_SPACES_LOADER, args: SocialSpacesChunkArgs::TopicSearch, label: "Topic Search".to_string() } }
}
#[component]
pub fn TopicDiscover() -> Element {
    rsx! { LazyVerticalBoundary { loader: SOCIAL_SPACES_LOADER, args: SocialSpacesChunkArgs::TopicDiscover, label: "Discover Topics".to_string() } }
}
#[component]
pub fn TopicFeed(topic: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: SOCIAL_SPACES_LOADER, args: SocialSpacesChunkArgs::TopicFeed { topic }, label: "Topic".to_string() } }
}
#[component]
pub fn TopicPostDetail(topic: String, post_id: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: SOCIAL_SPACES_LOADER, args: SocialSpacesChunkArgs::TopicPostDetail { topic, post_id }, label: "Topic Post".to_string() } }
}
#[component]
pub fn CommunityViewerLazy(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: SOCIAL_SPACES_LOADER, args: SocialSpacesChunkArgs::CommunityViewer { naddr }, label: "Community".to_string() } }
}
#[component]
pub fn GroupWorkspaceEmbedded(relay_url: String, group_id: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: SOCIAL_SPACES_LOADER, args: SocialSpacesChunkArgs::GroupWorkspaceEmbedded { relay_url, group_id }, label: "Group".to_string() } }
}
#[component]
pub fn ChatWorkspaceEmbedded(channel_id: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: SOCIAL_SPACES_LOADER, args: SocialSpacesChunkArgs::ChatWorkspaceEmbedded { channel_id }, label: "Channel".to_string() } }
}
#[component]
pub fn TopicSidebarLazy(#[props(default)] current_topic: Option<String>) -> Element {
    rsx! { LazyVerticalBoundary { loader: SOCIAL_SPACES_LOADER, args: SocialSpacesChunkArgs::TopicSidebar { current_topic }, label: "Topics".to_string(), compact: true } }
}
#[component]
pub fn TopicBadgeLazy(topic: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: SOCIAL_SPACES_LOADER, args: SocialSpacesChunkArgs::TopicBadge { topic }, label: "Topic".to_string(), compact: true } }
}
#[component]
pub fn CommunityEmbedEventLazy(event: Box<NostrEvent>) -> Element {
    rsx! { LazyVerticalBoundary { loader: SOCIAL_SPACES_LOADER, args: SocialSpacesChunkArgs::CommunityEmbedEvent { event }, label: "Community".to_string(), compact: true } }
}
#[component]
pub fn CommunityEmbedByNaddrLazy(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: SOCIAL_SPACES_LOADER, args: SocialSpacesChunkArgs::CommunityEmbedByNaddr { naddr }, label: "Community".to_string(), compact: true } }
}
