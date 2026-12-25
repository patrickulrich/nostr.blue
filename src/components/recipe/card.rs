//! Recipe cards — editorial photography-forward cards with SVG metadata cues
//! and O(1) Tier-3 Pin-to-Cookbook saving.
use super::tag_chip::RecipeTagChipSmall;
use crate::components::content_menu::{ContentMenu, ContentMenuType};
use crate::components::icons::{ChefHatIcon, ClockIcon, UtensilsIcon};
use crate::components::{PinSaveButton, UserAvatar};
use crate::hooks::use_author_metadata;
use crate::routes::Route;
use crate::stores::pin_boards_store::{BoardDomainId, PinContentType, PinReference};
use crate::stores::recipe_store::CachedRecipe;
use crate::utils::format::format_npub_short;
use crate::utils::validation::is_valid_http_url;
use dioxus::prelude::*;

struct RecipeCardData {
    title: String,
    image_url: Option<String>,
    naddr: String,
    a_tag: String,
    display_name: String,
    profile_picture: Option<String>,
}

fn use_recipe_card_data(recipe: &CachedRecipe) -> RecipeCardData {
    let author_pubkey = recipe.event.pubkey.to_hex();
    let author_metadata = use_author_metadata(author_pubkey.clone());
    let profile = author_metadata.read();
    RecipeCardData {
        title: recipe.metadata.title.clone(),
        image_url: recipe
            .metadata
            .primary_image()
            .filter(|u| is_valid_http_url(u))
            .cloned(),
        naddr: recipe.naddr.clone(),
        a_tag: recipe.a_tag.clone(),
        display_name: profile
            .as_ref()
            .and_then(crate::stores::profiles::display_name_or_name)
            .unwrap_or_else(|| format_npub_short(&author_pubkey)),
        profile_picture: profile.as_ref().and_then(|metadata| metadata.picture.clone()),
    }
}

/// Compact recipe grid card (used in chef profile & tag grids).
#[component]
pub fn RecipeCard(recipe: CachedRecipe) -> Element {
    let visibility =
        crate::stores::social::content_policy::use_event_visibility(recipe.event.clone());
    let RecipeCardData {
        title,
        image_url,
        naddr,
        a_tag,
        display_name,
        profile_picture,
    } = use_recipe_card_data(&recipe);
    let summary = recipe.metadata.summary.clone();
    let tags = recipe.metadata.tags.clone();
    let author_pubkey = recipe.event.pubkey.to_hex();
    let (prep_time, cook_time, servings) = if let Some(ref parsed) = recipe.parsed {
        (
            parsed.details.prep_time.clone(),
            parsed.details.cook_time.clone(),
            parsed.details.servings.clone(),
        )
    } else {
        (None, None, None)
    };
    let displayed_tags: Vec<String> = tags.iter().take(2).cloned().collect();
    let preview = summary
        .or_else(|| recipe.parsed.as_ref().and_then(|p| p.chef_notes.clone()))
        .map(|s| {
            if s.chars().count() > 80 {
                let truncated: String = s.chars().take(80).collect();
                format!("{}…", truncated.trim())
            } else {
                s
            }
        });
    let event_id = recipe.event.id.to_hex();
    if crate::stores::social::content_policy::is_hidden(&visibility.read()) {
        return rsx! {};
    }
    rsx! {
        div { class: "group relative bg-card rounded-2xl border border-border/80 overflow-hidden hover:border-primary/40 transition-all duration-200 hover:shadow-md flex flex-col",
            div { class: "absolute top-1.5 right-1.5 z-20 flex items-center gap-1",
                div {
                    onclick: move |e| e.stop_propagation(),
                    PinSaveButton {
                        content_type: PinContentType::Recipe,
                        reference: PinReference::Coordinate {
                            address: a_tag,
                            relay_hint: None,
                        },
                        title: Some(title.clone()),
                        image: image_url.clone(),
                        domain_preset: Some(BoardDomainId::Cookbook),
                        label: Some("Save to Cookbook".to_string()),
                        icon_only: true,
                    }
                }
                ContentMenu {
                    content_type: ContentMenuType::Recipe,
                    author_pubkey: author_pubkey.clone(),
                    naddr: naddr.clone(),
                    event_id: Some(event_id),
                }
            }
            Link {
                to: Route::RecipeDetail {
                    naddr: naddr.clone(),
                },
                class: "block flex-1 flex flex-col",
                div { class: "relative w-full aspect-[4/3] bg-muted overflow-hidden",
                    if let Some(ref img_url) = image_url {
                        img {
                            src: "{img_url}",
                            alt: "{title}",
                            class: "w-full h-full object-cover group-hover:scale-105 transition-transform duration-300",
                            loading: "lazy",
                        }
                    } else {
                        div { class: "w-full h-full flex items-center justify-center bg-gradient-to-br from-amber-500/15 via-muted to-orange-500/10",
                            ChefHatIcon { class: "w-8 h-8 text-primary/50".to_string() }
                        }
                    }
                    if let Some(ref time) = cook_time.as_ref().or(prep_time.as_ref()) {
                        div { class: "absolute bottom-1.5 left-1.5 inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-black/70 backdrop-blur-xs text-white text-[10px] font-medium",
                            ClockIcon { class: "w-3 h-3".to_string() }
                            "{time}"
                        }
                    }
                }
                div { class: "p-3 flex-1 flex flex-col gap-1.5",
                    h3 { class: "text-sm font-semibold line-clamp-2 text-foreground group-hover:text-primary transition-colors",
                        "{title}"
                    }
                    if let Some(ref srv) = servings {
                        p { class: "inline-flex items-center gap-1 text-[11px] text-muted-foreground",
                            UtensilsIcon { class: "w-3 h-3".to_string() }
                            "{srv}"
                        }
                    }
                    if let Some(ref text) = preview {
                        p { class: "text-xs text-muted-foreground line-clamp-2", "{text}" }
                    }
                    div { class: "flex-1" }
                    if !displayed_tags.is_empty() {
                        div { class: "flex flex-wrap gap-1",
                            for tag in displayed_tags {
                                RecipeTagChipSmall { tag, clickable: false }
                            }
                        }
                    }
                    div { class: "flex items-center gap-1.5 pt-1",
                        UserAvatar {
                            picture: profile_picture.clone(),
                            name: display_name.clone(),
                            class: "w-5 h-5 rounded-full overflow-hidden shrink-0".to_string(),
                            disc_class: "bg-muted text-[8px] font-semibold text-muted-foreground".to_string(),
                            alt: display_name.clone(),
                        }
                        span { class: "text-xs text-muted-foreground truncate", "{display_name}" }
                    }
                }
            }
        }
    }
}

/// Editorial photography-forward `aspect-[4/5]` Discover card with time pill,
/// author chip, and quiet hover Pin-to-Cookbook button.
#[component]
pub fn DiscoverRecipeCard(recipe: CachedRecipe) -> Element {
    let visibility =
        crate::stores::social::content_policy::use_event_visibility(recipe.event.clone());
    let RecipeCardData {
        title,
        image_url,
        naddr,
        a_tag,
        display_name,
        profile_picture,
    } = use_recipe_card_data(&recipe);
    if crate::stores::social::content_policy::is_hidden(&visibility.read()) {
        return rsx! {};
    }
    let time_pill = recipe
        .parsed
        .as_ref()
        .and_then(|p| p.details.total_time.clone().or_else(|| p.details.cook_time.clone()).or_else(|| p.details.prep_time.clone()));

    rsx! {
        div { class: "group relative aspect-[4/5] w-full rounded-2xl overflow-hidden border border-border/60 bg-muted hover:border-primary/40 hover:shadow-lg transition-all duration-300",
            Link {
                to: Route::RecipeDetail {
                    naddr: naddr.clone(),
                },
                class: "block w-full h-full",
                if let Some(ref photo) = image_url {
                    img {
                        src: "{photo}",
                        alt: "{title}",
                        loading: "lazy",
                        class: "absolute inset-0 w-full h-full object-cover group-hover:scale-105 transition-transform duration-500",
                    }
                    div { class: "absolute inset-0 bg-gradient-to-t from-black/85 via-black/20 to-black/10" }
                } else {
                    RecipeFallbackImage {}
                }

                // Top-left author pill
                div { class: "absolute top-2.5 left-2.5 flex items-center gap-1.5 max-w-[75%] pr-2 py-0.5 pl-0.5 rounded-full bg-black/45 backdrop-blur-sm text-white",
                    UserAvatar {
                        picture: profile_picture.clone(),
                        name: display_name.clone(),
                        class: "w-6 h-6 rounded-full overflow-hidden ring-1 ring-white/60 shrink-0".to_string(),
                        disc_class: "bg-muted text-[10px] font-semibold text-foreground".to_string(),
                        alt: display_name.clone(),
                    }
                    span { class: "text-[11px] font-medium truncate", "{display_name}" }
                }

                // Bottom editorial caption + cook time pill
                div { class: "absolute inset-x-0 bottom-0 p-3.5 space-y-1.5",
                    if let Some(ref t) = time_pill {
                        span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-white/15 backdrop-blur-sm text-white text-[10px] font-semibold",
                            ClockIcon { class: "w-3 h-3".to_string() }
                            "{t}"
                        }
                    }
                    h3 { class: "text-white font-bold text-sm leading-snug line-clamp-2 drop-shadow-xs",
                        "{title}"
                    }
                }
            }

            // Quiet hover Pin-to-Cookbook button (top-right)
            div {
                class: "absolute top-2 right-2 z-10 opacity-90 group-hover:opacity-100 transition",
                onclick: move |e| e.stop_propagation(),
                PinSaveButton {
                    content_type: PinContentType::Recipe,
                    reference: PinReference::Coordinate {
                        address: a_tag,
                        relay_hint: None,
                    },
                    title: Some(title),
                    image: image_url,
                    domain_preset: Some(BoardDomainId::Cookbook),
                    label: Some("Save to Cookbook".to_string()),
                    icon_only: true,
                    class: Some("p-1.5 rounded-full bg-black/50 backdrop-blur-sm text-white hover:bg-primary transition cursor-pointer".to_string()),
                }
            }
        }
    }
}

#[component]
fn RecipeFallbackImage() -> Element {
    rsx! {
        div { class: "absolute inset-0 bg-gradient-to-br from-amber-600/35 via-stone-700 to-orange-900/60 flex items-center justify-center",
            ChefHatIcon { class: "w-12 h-12 text-white/35".to_string() }
        }
    }
}

#[component]
pub fn RecipeCardSkeleton() -> Element {
    rsx! {
        div { class: "bg-card rounded-2xl border border-border overflow-hidden animate-pulse",
            div { class: "w-full aspect-[4/3] bg-muted" }
            div { class: "p-3 space-y-2",
                div { class: "h-4 bg-muted rounded w-full" }
                div { class: "h-4 bg-muted rounded w-3/4" }
                div { class: "h-3 bg-muted rounded w-1/2" }
            }
        }
    }
}

#[component]
pub fn DiscoverRecipeCardSkeleton() -> Element {
    rsx! {
        div { class: "aspect-[4/5] w-full bg-muted rounded-2xl animate-pulse" }
    }
}
