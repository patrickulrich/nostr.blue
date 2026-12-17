//! A recipe on a card. Two shapes, one account of the recipe and its
//! author: the grid card (160x237px, with its times, tags and a menu) and
//! the cover card of the Discover shelf (w-56 h-72, the title over the
//! photograph).
use super::tag_chip::RecipeTagChipSmall;
use crate::components::content_menu::{ContentMenu, ContentMenuType};
use crate::components::UserAvatar;
use crate::hooks::use_author_metadata;
use crate::routes::Route;
use crate::stores::recipe_store::CachedRecipe;
use crate::utils::truncate_pubkey;
use crate::utils::validation::css_safe_url;
use dioxus::prelude::*;

/// What a recipe card shows of a recipe and its author.
struct RecipeCardData {
    title: String,
    /// The photograph, when the recipe has one.
    image_url: Option<String>,
    naddr: String,
    /// The author as their profile names them; their pubkey, shortened,
    /// until the profile has answered.
    display_name: String,
    profile_picture: Option<String>,
}

fn use_recipe_card_data(recipe: &CachedRecipe) -> RecipeCardData {
    let author_pubkey = recipe.event.pubkey.to_hex();
    let author_metadata = use_author_metadata(author_pubkey.clone());
    let profile = author_metadata.read();
    RecipeCardData {
        title: recipe.metadata.title.clone(),
        image_url: recipe.metadata.primary_image().cloned(),
        naddr: recipe.naddr.clone(),
        display_name: profile
            .as_ref()
            .and_then(crate::stores::profiles::display_name_or_name)
            .unwrap_or_else(|| truncate_pubkey(&author_pubkey)),
        profile_picture: profile.as_ref().and_then(|metadata| metadata.picture.clone()),
    }
}

/// A recipe in a grid (160x237px): the photograph, the title, the times,
/// the tags and the author.
#[component]
pub fn RecipeCard(recipe: CachedRecipe) -> Element {
    let visibility =
        crate::stores::social::content_policy::use_event_visibility(recipe.event.clone());
    let RecipeCardData {
        title,
        image_url,
        naddr,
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
                format!("{}...", truncated.trim())
            } else {
                s
            }
        });
    let event_id = recipe.event.id.to_hex();
    if crate::stores::social::content_policy::is_hidden(&visibility.read()) {
        return rsx! {};
    }
    rsx! {
        div { class: "group relative bg-card rounded-lg border border-border overflow-hidden hover:border-primary/50 transition-all duration-200 hover:shadow-lg w-[160px]",
            div { class: "absolute top-1 right-1 z-20",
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
                div { class: "relative w-full h-24 bg-muted overflow-hidden",
                    if let Some(ref img_url) = image_url
                        .as_ref()
                        .filter(|url| !url.trim().is_empty() && crate::utils::validation::is_valid_http_url(url))
                    {
                        img {
                            src: "{img_url}",
                            alt: "{title}",
                            class: "w-full h-full object-cover group-hover:scale-105 transition-transform duration-200",
                            loading: "lazy",
                        }
                    } else {
                        div { class: "w-full h-full flex items-center justify-center bg-gradient-to-br from-primary/20 to-primary/5",
                            span { class: "text-3xl", "🍳" }
                        }
                    }
                    if let Some(ref time) = cook_time {
                        div { class: "absolute top-1 left-1 px-1.5 py-0.5 bg-black/70 text-white text-xs rounded",
                            "⏱️ {time}"
                        }
                    }
                }
                div { class: "p-2 flex-1 flex flex-col gap-1",
                    h3 { class: "text-sm font-semibold line-clamp-2 group-hover:text-primary transition-colors",
                        "{title}"
                    }
                    {
                        let mut meta_parts: Vec<String> = Vec::new();
                        if let Some(ref pt) = prep_time {
                            meta_parts.push(format!("⏲️ {}", pt));
                        }
                        if let Some(ref ct) = cook_time
                            && prep_time.is_none() {
                                meta_parts.push(format!("⏱️ {}", ct));
                            }
                        if let Some(ref srv) = servings {
                            meta_parts.push(format!("🍽️ {}", srv));
                        }
                        if !meta_parts.is_empty() {
                            rsx! {
                                p { class: "text-[10px] text-muted-foreground", "{meta_parts.join(\" · \")}" }
                            }
                        } else {
                            rsx! {}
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
                    div { class: "flex items-center gap-1 mt-1",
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

/// A recipe on the Discover shelf (w-56 h-72): the photograph fills the
/// card, the author's picture sits at the top left and the title at the
/// bottom.
#[component]
pub fn DiscoverRecipeCard(recipe: CachedRecipe) -> Element {
    let RecipeCardData {
        title,
        image_url,
        naddr,
        display_name,
        profile_picture,
    } = use_recipe_card_data(&recipe);
    // The photograph goes into a stylesheet, so it has to be a URL that
    // cannot break out of `url('...')`.
    let photo = image_url.as_deref().and_then(css_safe_url);
    rsx! {
        div { class: "group relative rounded-xl overflow-hidden hover:scale-[1.02] transition-transform duration-200 w-56 h-72 shrink-0 cursor-pointer",
            Link {
                to: Route::RecipeDetail {
                    naddr: naddr.clone(),
                },
                class: "block w-full h-full",
                if let Some(photo) = photo {
                    div {
                        class: "absolute inset-0",
                        style: "background-image: url('{photo}'); background-size: cover; background-position: center;",
                        div { class: "absolute inset-0 bg-black/20 group-hover:bg-black/10 transition-colors" }
                    }
                } else {
                    RecipeFallbackImage {}
                }
                div { class: "absolute top-3 left-3",
                    UserAvatar {
                        picture: profile_picture.clone(),
                        name: display_name.clone(),
                        class: "w-8 h-8 rounded-full overflow-hidden ring-2 ring-white".to_string(),
                        disc_class: "bg-muted text-xs font-semibold text-muted-foreground".to_string(),
                        alt: display_name.clone(),
                    }
                }
                div { class: "absolute inset-x-0 bottom-0 p-4 bg-gradient-to-t from-black/80 via-black/60 to-transparent",
                    h3 { class: "text-white font-semibold text-sm line-clamp-2", "{title}" }
                }
            }
        }
    }
}

/// The pan that stands in for a recipe without a usable photograph.
#[component]
fn RecipeFallbackImage() -> Element {
    rsx! {
        div { class: "absolute inset-0 bg-gradient-to-br from-gray-200 to-gray-300 flex items-center justify-center",
            span { class: "text-5xl opacity-50", "🍳" }
        }
    }
}

/// Skeleton loader for the grid card.
#[component]
pub fn RecipeCardSkeleton() -> Element {
    rsx! {
        div { class: "bg-card rounded-lg border border-border overflow-hidden animate-pulse w-[160px] min-h-[237px]",
            div { class: "w-full h-24 bg-muted" }
            div { class: "p-2 space-y-2",
                div { class: "h-4 bg-muted rounded w-full" }
                div { class: "h-4 bg-muted rounded w-3/4" }
                div { class: "h-3 bg-muted rounded w-full" }
                div { class: "flex gap-1 pt-1",
                    div { class: "h-4 w-12 bg-muted rounded-full" }
                    div { class: "h-4 w-10 bg-muted rounded-full" }
                }
                div { class: "flex items-center gap-1 pt-1",
                    div { class: "w-5 h-5 rounded-full bg-muted" }
                    div { class: "h-3 w-16 bg-muted rounded" }
                }
            }
        }
    }
}

/// Skeleton loader for the cover card.
#[component]
pub fn DiscoverRecipeCardSkeleton() -> Element {
    rsx! {
        div { class: "shrink-0 w-56 h-72 bg-muted rounded-xl animate-pulse" }
    }
}
