//! Repository Static Pages (NIP-5A) Management Page
//!
//! Renders `RepoPagesPanel` (expanded by default) inside `CodeRepoShell`.
use crate::components::code::repo_pages_panel::RepoPagesPanel;
use crate::components::code::CodeRepoShell;
use crate::components::icons;
use crate::hooks::{use_nostr_resource_public_for, NostrResourceState};
use crate::services::git_hosting::repository::fetch_repository;
use crate::stores::auth_store;
use dioxus::prelude::*;

#[component]
pub fn CodeRepoPages(naddr: String) -> Element {
    let auth = auth_store::AUTH_STATE.read();
    let user_pubkey = auth.pubkey.clone().unwrap_or_default();
    let mut repo = use_nostr_resource_public_for(&naddr, |naddr: String| async move {
        fetch_repository(&naddr).await
    });
    let repo_state = repo.state();

    let (subtitle, is_owner) = match &*repo_state.read() {
        NostrResourceState::Loaded(r) => (
            Some(r.display_name().to_string()),
            user_pubkey.eq_ignore_ascii_case(&r.pubkey),
        ),
        _ => (None, false),
    };

    rsx! {
        CodeRepoShell {
            naddr: naddr.clone(),
            title: "Static Pages".to_string(),
            subtitle,
            title_icon: Some(rsx! { icons::GlobeIcon { class: "w-4 h-4".to_string() } }),
            active_tab: Some("pages".to_string()),
            is_owner,
            max_width: "max-w-4xl".to_string(),
            match &*repo_state.read() {
                NostrResourceState::Loading | NostrResourceState::Initializing => rsx! {
                    div { class: "space-y-4 animate-pulse",
                        div { class: "h-7 bg-muted rounded w-56" }
                        div { class: "h-44 bg-muted rounded-2xl" }
                    }
                },
                NostrResourceState::Error(err) => rsx! {
                    div { class: "nb-orb-surface rounded-2xl border border-destructive/30 p-8 text-center space-y-3",
                        p { class: "text-sm text-destructive", "{err}" }
                        button {
                            r#type: "button",
                            class: "px-4 py-1.5 text-xs font-semibold rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                            onclick: move |_| repo.restart(),
                            "Retry"
                        }
                    }
                },
                NostrResourceState::Loaded(r) => rsx! {
                    div { class: "space-y-4",
                        p { class: "text-sm text-muted-foreground",
                            "Deploy and manage decentralized NIP-5A Blossom-backed static sites for this repository."
                        }
                        RepoPagesPanel {
                            repo: r.clone(),
                            naddr: naddr.clone(),
                            is_owner,
                            expanded_by_default: true,
                        }
                    }
                },
                NostrResourceState::AuthRequired => rsx! {},
            }
        }
    }
}
