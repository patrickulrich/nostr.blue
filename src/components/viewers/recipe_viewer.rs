use crate::components::icons::{
    ArrowLeftIcon, ChefHatIcon, EditSquareIcon, GitForkIcon, ShareNodesAltIcon, ZapOutlineIcon,
};
use crate::components::{
    ClientInitializing, PublishQueueIndicator, RecipeDetailView, RecipeDetailViewSkeleton,
    ShareModal, ShareTarget, ZapModal,
};
use crate::hooks::{use_nostr_resource_public_for, NostrResourceState};
use crate::routes::Route;
use crate::stores::auth_store;
use crate::stores::nostr_client::HAS_SIGNER;
use crate::stores::recipe_store;
use dioxus::prelude::*;

#[component]
pub fn RecipeViewer(naddr: String) -> Element {
    let recipe = use_nostr_resource_public_for(&naddr, |naddr_str: String| async move {
        match recipe_store::fetch_recipe_by_naddr(&naddr_str).await {
            Ok(Some(r)) => Ok(r),
            Ok(None) => Err("Recipe not found".to_string()),
            Err(e) => Err(e),
        }
    });
    let recipe_state = recipe.state();
    let is_owner = use_memo(move || {
        if let NostrResourceState::Loaded(r) = &*recipe_state.read()
            && let Some(pubkey) = auth_store::get_pubkey()
        {
            return r.event.pubkey.to_hex() == pubkey;
        }
        false
    });
    let mut show_zap_modal = use_signal(|| false);
    let mut show_share_modal = use_signal(|| false);

    let header_title = match &*recipe_state.read() {
        NostrResourceState::Loaded(r) => r.metadata.title.clone(),
        _ => "Recipe".to_string(),
    };

    rsx! {
        div { class: "min-h-screen",
            // Unified 52px frosted sticky header
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top print:hidden",
                div { class: "max-w-5xl mx-auto h-[52px] px-3 sm:px-5 flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2 min-w-0",
                        Link {
                            to: Route::RecipesHome {},
                            class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition shrink-0",
                            title: "Back to Recipes",
                            ArrowLeftIcon { class: "w-4 h-4".to_string() }
                        }
                        ChefHatIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                        span { class: "text-sm sm:text-base font-bold text-foreground truncate",
                            "{header_title}"
                        }
                    }

                    div { class: "flex items-center gap-1 shrink-0",
                        if matches!(&*recipe_state.read(), NostrResourceState::Loaded(_)) {
                            button {
                                r#type: "button",
                                class: "p-2 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                                onclick: move |_| show_share_modal.set(true),
                                title: "Share recipe",
                                ShareNodesAltIcon { class: "w-4 h-4".to_string() }
                            }
                            if *HAS_SIGNER.read() {
                                button {
                                    r#type: "button",
                                    class: "p-2 rounded-full hover:bg-accent text-amber-500 transition cursor-pointer",
                                    onclick: move |_| show_zap_modal.set(true),
                                    title: "Zap chef",
                                    ZapOutlineIcon { class: "w-4 h-4".to_string() }
                                }
                                Link {
                                    to: Route::RecipeFork { naddr: naddr.clone() },
                                    class: "inline-flex items-center gap-1 px-3 py-1.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition ml-1",
                                    if *is_owner.read() {
                                        EditSquareIcon { class: "w-3.5 h-3.5".to_string() }
                                        "Edit"
                                    } else {
                                        GitForkIcon { class: "w-3.5 h-3.5".to_string() }
                                        "Fork"
                                    }
                                }
                            }
                        }
                        PublishQueueIndicator {}
                    }
                }
            }

            div { class: "px-3 sm:px-5 py-5",
                match &*recipe_state.read() {
                    NostrResourceState::Initializing | NostrResourceState::AuthRequired => rsx! {
                        ClientInitializing {}
                    },
                    NostrResourceState::Loading => rsx! {
                        RecipeDetailViewSkeleton {}
                    },
                    NostrResourceState::Error(e) => rsx! {
                        div { class: "flex flex-col items-center justify-center py-14 text-center space-y-3",
                            ChefHatIcon { class: "w-10 h-10 text-muted-foreground/40".to_string() }
                            h2 { class: "text-xl font-bold text-foreground", "Recipe Not Found" }
                            p { class: "text-sm text-muted-foreground max-w-md", "{e}" }
                            Link {
                                to: Route::RecipesHome {},
                                class: "px-4 py-2 rounded-full bg-primary text-primary-foreground text-sm font-semibold hover:bg-primary/90 transition",
                                "Browse Recipes"
                            }
                        }
                    },
                    NostrResourceState::Loaded(r) => rsx! {
                        RecipeDetailView { recipe: r.clone() }
                        if *show_zap_modal.read() {
                            ZapModal {
                                recipient_pubkey: r.event.pubkey.to_hex(),
                                recipient_name: r.metadata.title.clone(),
                                event_id: Some(r.event.id.to_hex()),
                                zap_splits: nostrblue_protocol::zap_splits::parse_zap_splits(r.event.tags.as_slice()),
                                zapraiser_target_sats: nostrblue_protocol::zap_splits::parse_zapraiser_sats(r.event.tags.as_slice()),
                                on_close: move |_| show_zap_modal.set(false),
                            }
                        }
                        if *show_share_modal.read() {
                            ShareModal {
                                target: ShareTarget::event(&r.event.clone(), None),
                                on_close: move |_| show_share_modal.set(false),
                            }
                        }
                    },
                }
            }
        }
    }
}
