use crate::components::{icons, CodeRepoCard};
use crate::hooks::{use_nostr_resource, NostrResourceState};
use crate::routes::Route;
use crate::services::git_hosting::fetch_user_repositories;
use crate::stores::auth_store;
use dioxus::prelude::*;
use nostr::key::PublicKey;
use crate::components::ApiAuthRequiredState;

#[component]
pub fn CodeRepositories() -> Element {
    let auth = auth_store::AUTH_STATE.read();
    let pubkey_hex = auth.pubkey.clone().unwrap_or_default();

    let repos = use_nostr_resource(move || {
        let pk = pubkey_hex.clone();
        async move {
            if pk.is_empty() {
                return Err("No public key".to_string());
            }
            let pubkey = PublicKey::parse(&pk).map_err(|_| "Invalid public key")?;
            fetch_user_repositories(&pubkey, 50)
                .await
                .map_err(|e| e.to_string())
        }
    });

    if !auth.is_authenticated {
        return rsx! {
ApiAuthRequiredState {
                description: Some("Connect with your Nostr identity to view and manage your repositories.".to_string()),
                back_to: Some(Route::CodeHome {}),
                back_label: "← Back to Code".to_string(),
            }
        };
    }
    rsx! {
        div { class: "min-h-screen",
            div { class: "sticky top-0 z-20 bg-background/80 backdrop-blur-sm border-b border-border",
                div { class: "p-4 flex items-center justify-between",
                    div { class: "flex items-center gap-3",
                        Link {
                            to: Route::CodeHome {},
                            class: "text-muted-foreground hover:text-foreground",
                            icons::ArrowLeftIcon { class: "w-5 h-5" }
                        }
                        h1 { class: "text-xl font-bold flex items-center gap-2",
                            crate::components::icons::GithubIcon { class: "w-5 h-5".to_string() }
                            "My Repositories"
                        }
                    }
                    Link {
                        to: Route::CodeImport {},
                        class: "px-3 py-1.5 text-sm bg-primary text-primary-foreground rounded-lg hover:opacity-90 transition flex items-center gap-1",
                        crate::components::icons::UploadIcon { class: "w-4 h-4".to_string() }
                        "Import"
                    }
                }
            }
            div { class: "p-4",
                div { class: "mb-6 p-4 bg-blue-500/10 rounded-lg border border-blue-500/20",
                    div { class: "flex items-start gap-3",
                        div { class: "w-8 h-8 rounded-lg bg-blue-500/20 flex items-center justify-center shrink-0",
                            crate::components::icons::GitBranchIcon { class: "w-4 h-4 text-blue-500".to_string() }
                        }
                        div {
                            p { class: "text-sm",
                                span { class: "font-medium", "NIP-34 Git Repositories" }
                                span { class: "text-muted-foreground",
                                    " - Manage issues, pull requests, and collaborate without centralized servers."
                                }
                            }
                        }
                    }
                }
                match &*repos.state().read() {
                    NostrResourceState::Loaded(list) if !list.is_empty() => rsx! {
                        div { class: "space-y-3",
                            for repo in list.iter() {
                                CodeRepoCard { key: "{repo.event_id}", repo: repo.clone() }
                            }
                        }
                    },
                    NostrResourceState::Loaded(_) => rsx! {
                        EmptyState {}
                    },
                    NostrResourceState::Error(e) => rsx! {
                        div { class: "text-center py-12 text-destructive", "Error loading repositories: {e}" }
                    },
                    _ => rsx! {
                        LoadingState {}
                    },
                }
            }
        }
    }
}

#[component]
fn EmptyState() -> Element {
    rsx! {
        div { class: "text-center py-16",
            div { class: "w-20 h-20 mx-auto mb-6 rounded-full bg-muted flex items-center justify-center",
                crate::components::icons::GithubIcon { class: "w-10 h-10 text-muted-foreground".to_string() }
            }
            h3 { class: "font-semibold text-xl mb-2", "No Repositories Yet" }
            p { class: "text-muted-foreground max-w-md mx-auto mb-6",
                "Import a Git repository from GitHub, GitLab, or Codeberg to start hosting your code on Nostr."
            }
            Link {
                to: Route::CodeImport {},
                class: "inline-flex items-center gap-2 px-6 py-3 bg-primary text-primary-foreground rounded-lg hover:opacity-90 transition font-medium",
                crate::components::icons::UploadIcon { class: "w-5 h-5".to_string() }
                "Import Your First Repository"
            }
        }
    }
}

#[component]
fn LoadingState() -> Element {
    rsx! {
        div { class: "space-y-3",
            for i in 0..5 {
                div {
                    key: "{i}",
                    class: "p-4 border border-border rounded-lg animate-pulse",
                    div { class: "flex items-start gap-3",
                        div { class: "w-10 h-10 rounded-lg bg-muted" }
                        div { class: "flex-1",
                            div { class: "h-4 bg-muted rounded w-1/3 mb-2" }
                            div { class: "h-3 bg-muted rounded w-1/4" }
                        }
                    }
                    div { class: "h-3 bg-muted rounded w-2/3 mt-3" }
                    div { class: "flex gap-4 mt-3",
                        div { class: "h-3 bg-muted rounded w-12" }
                        div { class: "h-3 bg-muted rounded w-12" }
                    }
                }
            }
        }
    }
}
