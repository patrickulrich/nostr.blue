//! Recipe Chef Profile & Showcase Page (`/recipes/chef/:npub`)
//!
//! Unified 52px frosted header, optional `kind 30078` Chef Showcase customization
//! (`d = "zapcooking-kitchen-page"`), SVG empty states, and paginated chef recipe grid.
use crate::components::icons::{ArrowLeftIcon, ChefHatIcon, SparklesIcon, UtensilsIcon};
use crate::components::{PublishQueueIndicator, RecipeCard, RecipeCardSkeleton};
use crate::hooks::use_author_metadata;
use crate::routes::Route;
use crate::stores::nostr_client;
use crate::stores::recipe_store::{self, CachedRecipe};
use crate::utils::format::format_npub_short;
use crate::utils::validation::is_valid_http_url;
use dioxus::prelude::*;
use nostr_sdk::prelude::*;
use std::time::Duration;

const KIND_APP_DATA: u16 = 30078;
const CHEF_SHOWCASE_D_TAG: &str = "zapcooking-kitchen-page";

#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChefShowcase {
    #[serde(default)]
    banner: Option<String>,
    #[serde(default)]
    tagline: Option<String>,
    #[serde(default)]
    bio: Option<String>,
    #[serde(default)]
    specialty: Option<String>,
}

#[component]
pub fn RecipeChef(npub: String) -> Element {
    let mut recipes = use_signal(Vec::<CachedRecipe>::new);
    let mut showcase = use_signal(|| None::<ChefShowcase>);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let mut has_more = use_signal(|| true);
    let mut oldest_timestamp = use_signal(|| None::<u64>);
    let mut pagination_loading = use_signal(|| false);

    let fetch_guard = crate::hooks::use_stale_guard();

    let pubkey_hex = use_memo(use_reactive(&npub, |npub| {
        if npub.starts_with("npub")
            && let Ok(key) = PublicKey::from_bech32(&npub)
        {
            return Some(key.to_hex());
        }
        if PublicKey::from_hex(&npub).is_ok() {
            return Some(npub.clone());
        }
        None
    }));

    let chef_metadata = use_author_metadata(pubkey_hex.read().clone().unwrap_or_default());

    use_effect(move || {
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        let pubkey_opt = pubkey_hex.read().clone();
        if !client_initialized || (has_signer && !relays_applied) {
            return;
        }
        let Some(pubkey_str) = pubkey_opt else {
            error.set(Some("Invalid public key".to_string()));
            loading.set(false);
            return;
        };
        let stamp = fetch_guard.bump();
        loading.set(true);
        error.set(None);
        showcase.set(None);
        recipes.set(Vec::new());
        oldest_timestamp.set(None);
        has_more.set(true);

        let pk_for_showcase = pubkey_str.clone();
        spawn(async move {
            if let Ok(pk) = PublicKey::from_hex(&pk_for_showcase) {
                let filter = Filter::new()
                    .author(pk)
                    .kind(Kind::Custom(KIND_APP_DATA))
                    .identifier(CHEF_SHOWCASE_D_TAG)
                    .limit(2);
                if let Ok(events) =
                    nostr_client::fetch_events_db_merge(filter, Duration::from_secs(4)).await
                    && !fetch_guard.is_stale(stamp)
                    && let Some(newest) = events
                        .iter()
                        .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)))
                    && let Ok(parsed) = serde_json::from_str::<ChefShowcase>(&newest.content)
                {
                    showcase.set(Some(parsed));
                }
            }
        });

        spawn(async move {
            match recipe_store::fetch_recipes_by_author(&pubkey_str, 50, None).await {
                Ok(recipe_list) => {
                    if fetch_guard.is_stale(stamp) {
                        return;
                    }
                    if let Some(last) = recipe_list.last() {
                        oldest_timestamp.set(Some(last.event.created_at.as_secs()));
                    }
                    has_more.set(recipe_list.len() >= 50);
                    recipes.set(recipe_list);
                    loading.set(false);
                }
                Err(e) => {
                    if fetch_guard.is_stale(stamp) {
                        return;
                    }
                    error.set(Some(e));
                    loading.set(false);
                }
            }
        });
    });

    let load_more = move |_| {
        if *pagination_loading.peek() || !*has_more.peek() {
            return;
        }
        let Some(pubkey_str) = pubkey_hex.peek().clone() else {
            return;
        };
        pagination_loading.set(true);
        let until = *oldest_timestamp.peek();
        spawn(async move {
            match recipe_store::fetch_recipes_by_author(&pubkey_str, 50, until).await {
                Ok(new_recipes) => {
                    if new_recipes.is_empty() {
                        has_more.set(false);
                    } else {
                        if let Some(last) = new_recipes.last() {
                            oldest_timestamp.set(Some(last.event.created_at.as_secs()));
                        }
                        recipes.write().extend(new_recipes);
                    }
                    pagination_loading.set(false);
                }
                Err(e) => {
                    log::error!("Failed to load more recipes: {}", e);
                    pagination_loading.set(false);
                }
            }
        });
    };

    let display_name = chef_metadata
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| {
            pubkey_hex
                .read()
                .clone()
                .map(|pk| format_npub_short(&pk))
                .unwrap_or_else(|| "Unknown Chef".to_string())
        });
    let profile_picture = chef_metadata
        .read()
        .as_ref()
        .and_then(|m| m.picture.clone())
        .filter(|u| is_valid_http_url(u));
    let bio = chef_metadata.read().as_ref().and_then(|m| m.about.clone());
    let showcase_data = showcase.read().clone();
    let showcase_banner = showcase_data
        .as_ref()
        .and_then(|s| s.banner.clone())
        .filter(|u| is_valid_http_url(u));
    let avatar_letter = display_name
        .chars()
        .next()
        .unwrap_or('?')
        .to_uppercase()
        .to_string();
    let chef_recipe_count = recipes.read().len();
    let chef_recipe_text = if chef_recipe_count == 1 {
        "recipe"
    } else {
        "recipes"
    };

    rsx! {
        div { class: "min-h-screen",
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top",
                div { class: "max-w-[1600px] mx-auto h-[52px] px-3 sm:px-5 flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2 min-w-0",
                        Link {
                            to: Route::RecipesHome {},
                            class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition shrink-0",
                            title: "Back to Recipes",
                            ArrowLeftIcon { class: "w-4 h-4".to_string() }
                        }
                        ChefHatIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                        span { class: "text-sm sm:text-base font-bold text-foreground truncate",
                            "{display_name}"
                        }
                    }
                    PublishQueueIndicator {}
                }
            }

            if !*nostr_client::CLIENT_INITIALIZED.read()
                || (*loading.read() && recipes.read().is_empty())
            {
                div { class: "max-w-[1600px] mx-auto p-4 sm:p-6",
                    div { class: "flex items-start gap-4 mb-8 p-5 bg-card border border-border rounded-2xl animate-pulse",
                        div { class: "w-20 h-20 rounded-full bg-muted shrink-0" }
                        div { class: "flex-1 space-y-3",
                            div { class: "h-6 w-48 bg-muted rounded" }
                            div { class: "h-4 w-full bg-muted rounded" }
                            div { class: "h-4 w-24 bg-muted rounded" }
                        }
                    }
                    div { class: "h-6 w-48 bg-muted rounded animate-pulse mb-4" }
                    div { class: "grid gap-4 grid-cols-2 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5",
                        for i in 0..10 {
                            RecipeCardSkeleton { key: "chef-sk-{i}" }
                        }
                    }
                }
            } else if pubkey_hex.read().is_none() {
                div { class: "max-w-lg mx-auto px-4 py-16 text-center space-y-3",
                    div { class: "w-14 h-14 mx-auto rounded-2xl bg-muted flex items-center justify-center text-muted-foreground",
                        UtensilsIcon { class: "w-7 h-7".to_string() }
                    }
                    h2 { class: "text-xl font-bold text-foreground", "Chef Not Found" }
                    p { class: "text-sm text-muted-foreground", "Invalid public key format." }
                    Link {
                        to: Route::RecipesHome {},
                        class: "inline-flex items-center px-4 py-2 bg-primary text-primary-foreground rounded-full text-xs font-semibold hover:bg-primary/90 transition",
                        "Browse Recipes"
                    }
                }
            } else {
                div { class: "max-w-[1600px] mx-auto p-4 sm:p-6 space-y-6",
                    div { class: "rounded-2xl border border-border/80 bg-card overflow-hidden",
                        if let Some(ref banner_url) = showcase_banner {
                            div { class: "h-36 sm:h-48 w-full bg-muted overflow-hidden",
                                img {
                                    src: "{banner_url}",
                                    alt: "{display_name} kitchen banner",
                                    class: "w-full h-full object-cover",
                                }
                            }
                        }
                        div { class: "p-5 flex items-start gap-4",
                            div { class: "w-20 h-20 rounded-full overflow-hidden bg-muted flex items-center justify-center shrink-0 ring-2 ring-border",
                                if let Some(ref pic_url) = profile_picture {
                                    img {
                                        src: "{pic_url}",
                                        alt: "{display_name}",
                                        class: "w-full h-full object-cover",
                                    }
                                } else {
                                    span { class: "text-3xl font-semibold text-muted-foreground",
                                        "{avatar_letter}"
                                    }
                                }
                            }
                            div { class: "flex-1 min-w-0 space-y-1.5",
                                div { class: "flex flex-wrap items-center gap-2",
                                    h1 { class: "text-xl font-bold text-foreground flex items-center gap-2",
                                        ChefHatIcon { class: "w-5 h-5 text-primary shrink-0".to_string() }
                                        "{display_name}"
                                    }
                                    if let Some(spec) = showcase_data.as_ref().and_then(|s| s.specialty.as_deref()).filter(|s| !s.trim().is_empty()) {
                                        span { class: "inline-flex items-center gap-1 px-2.5 py-0.5 rounded-full text-[11px] font-semibold bg-primary/10 text-primary",
                                            SparklesIcon { class: "w-3 h-3".to_string() }
                                            "{spec}"
                                        }
                                    }
                                }
                                if let Some(tagline) = showcase_data.as_ref().and_then(|s| s.tagline.as_deref()).filter(|s| !s.trim().is_empty()) {
                                    p { class: "text-sm font-medium text-foreground/90", "{tagline}" }
                                }
                                if let Some(about_text) = showcase_data
                                    .as_ref()
                                    .and_then(|s| s.bio.as_deref())
                                    .filter(|s| !s.trim().is_empty())
                                    .or(bio.as_deref())
                                {
                                    p { class: "text-sm text-muted-foreground line-clamp-3",
                                        "{about_text}"
                                    }
                                }
                                div { class: "flex flex-wrap items-center gap-3 pt-1 text-xs text-muted-foreground",
                                    span { class: "font-semibold text-foreground",
                                        "{chef_recipe_count} {chef_recipe_text}"
                                    }
                                    if let Some(ref pk) = *pubkey_hex.read() {
                                        Link {
                                            to: Route::AddressViewer {
                                                address: crate::utils::nips::nip19_urls::profile_route_id(pk),
                                            },
                                            class: "text-primary font-medium hover:underline",
                                            "View full profile →"
                                        }
                                    }
                                }
                            }
                        }
                    }

                    h2 { class: "text-lg font-bold text-foreground", "Recipes by {display_name}" }
                    if let Some(err) = error.read().as_ref() {
                        div { class: "p-4 bg-destructive/10 text-destructive rounded-xl text-sm",
                            "{err}"
                        }
                    } else if recipes.read().is_empty() {
                        div { class: "flex flex-col items-center justify-center py-14 text-center border border-dashed border-border rounded-2xl space-y-2",
                            UtensilsIcon { class: "w-9 h-9 text-muted-foreground/40".to_string() }
                            h3 { class: "text-base font-semibold text-foreground", "No recipes yet" }
                            p { class: "text-muted-foreground text-xs",
                                "This chef hasn't published any recipes on connected relays."
                            }
                        }
                    } else {
                        div { class: "grid gap-4 grid-cols-2 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5",
                            for recipe in recipes.read().iter() {
                                RecipeCard {
                                    key: "{recipe.naddr}",
                                    recipe: recipe.clone(),
                                }
                            }
                        }
                        if *has_more.read() {
                            div { class: "flex justify-center pt-4",
                                button {
                                    r#type: "button",
                                    class: "px-5 py-2.5 bg-muted hover:bg-muted/80 rounded-full text-xs font-semibold transition disabled:opacity-50 cursor-pointer",
                                    disabled: *pagination_loading.read(),
                                    onclick: load_more,
                                    if *pagination_loading.read() {
                                        span { class: "inline-block w-3.5 h-3.5 border-2 border-primary border-t-transparent rounded-full animate-spin mr-2" }
                                        "Loading…"
                                    } else {
                                        "Load More"
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
