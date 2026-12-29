//! Recipe Detail View Component
//! Editorial cooking workspace with multi-image carousel, serving scaler, US↔Metric unit
//! switcher, allergen & swap intelligence, phase badges, 1-tap inline timers, Kitchen Tools,
//! Keepers, Cookbooks (§15), Dinner Party planner, Kitchen Soundtrack, PlatedBy, Voice Tips,
//! Star Ratings, and Print/Markdown export.
use super::kitchen_tools::{ActiveKitchenTimer, KitchenTimerDock, KitchenToolsModal};
use super::social_kitchen::{
    HostDinnerPartyModal, KitchenSoundtrackPill, PlatedBySection, VoiceKitchenTipsSection,
};
use super::tag_chip::RecipeTagChip;
use crate::components::icons::{
    AlertTriangleIcon, BookmarkIcon, BookOpenIcon, CalendarDaysIcon, CheckIcon, ChefHatIcon,
    ChevronLeftAlt2Icon, ChevronRightAlt2Icon, ClockIcon, DownloadIcon, EditSquareIcon,
    GitForkIcon, PlayIcon, PrinterIcon, ShareNodesAlt2Icon, ShoppingBagIcon, SparklesIcon,
    TimerIcon, UtensilsIcon, XIcon,
};
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::{
    AuthorHeader, EntityRatingSummary, EntityRatingsList, Modal, PinSaveButton, SanitizedMarkdown,
    WotAuthorCue,
};
use crate::hooks::use_author_metadata;
use crate::routes::Route;
use crate::stores::auth_store;
use crate::stores::content::kitchen_store;
use crate::stores::nostr_client::HAS_SIGNER;
use crate::stores::pin_boards_store::{BoardDomainId, PinContentType, PinReference};
use crate::stores::recipe_store::{self, CachedRecipe};
use crate::utils::format::format_npub_short;
use crate::utils::time::format_relative_time;
use crate::utils::validation::is_valid_http_url;
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostrblue_protocol::ratings::RatingMark;
use nostrblue_protocol::recipes::allergens::{detect_allergens, find_swaps_for_ingredients};
use nostrblue_protocol::recipes::cookbook_export::render_recipe_markdown;
use nostrblue_protocol::recipes::kitchen::compute_grocery_diff;
use nostrblue_protocol::recipes::phases::{classify_step_phase, extract_step_timers};
use nostrblue_protocol::recipes::scaling::{parse_base_servings, scale_ingredient_line};
use nostrblue_protocol::recipes::units::{convert_ingredient_line, convert_temperatures, UnitSystem};
use std::time::Duration;

#[component]
pub fn RecipeDetailView(recipe: CachedRecipe) -> Element {
    let toast = consume_toast();
    let title = recipe.metadata.title.clone();
    let images: Vec<String> = recipe
        .metadata
        .images
        .iter()
        .filter(|u| is_valid_http_url(u))
        .cloned()
        .collect();
    let primary_image = images.first().cloned();
    let summary = recipe.metadata.summary.clone();
    let tags = recipe.metadata.tags.clone();
    let naddr = recipe.naddr.clone();
    let a_tag = recipe.a_tag.clone();
    let created_at_str = format_relative_time(recipe.event.created_at);
    let author_pubkey = recipe.event.pubkey.to_hex();
    let has_signer = *HAS_SIGNER.read();

    let is_owner = use_memo({
        let author_pk = author_pubkey.clone();
        move || auth_store::get_pubkey().is_some_and(|pk| pk == author_pk)
    });

    // Hydrate personal keepers once when signed in
    use_effect(use_reactive(&has_signer, move |signed_in| {
        if signed_in {
            spawn(async {
                let _ = recipe_store::load_kitchen_keepers().await;
            });
        }
    }));

    let mut hero_index = use_signal(|| 0usize);
    let mut scale_factor = use_signal(|| 1.0_f64);
    let mut unit_system = use_signal(|| UnitSystem::Original);
    let mut checked_ingredients = use_signal(Vec::<usize>::new);
    let mut completed_steps = use_signal(Vec::<usize>::new);
    let mut show_swaps = use_signal(|| false);
    let mut show_tools = use_signal(|| false);
    let mut show_dinner_party = use_signal(|| false);
    let mut show_grocery_modal = use_signal(|| false);
    let mut grocery_excluded = use_signal(Vec::<String>::new);
    let mut grocery_saving = use_signal(|| false);
    let mut share_copied = use_signal(|| false);
    let mut active_timers = use_signal(Vec::<ActiveKitchenTimer>::new);

    let author_metadata = use_author_metadata(author_pubkey.clone());
    let display_name = author_metadata
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| format_npub_short(&author_pubkey));
    let profile_picture = author_metadata
        .read()
        .as_ref()
        .and_then(|m| m.picture.clone());

    let parsed = recipe.parsed.clone().unwrap_or_else(|| {
        nostrblue_protocol::recipes::recipe::parse_recipe_lenient(&recipe.event.content)
    });
    let base_servings = parsed
        .details
        .servings
        .as_deref()
        .and_then(parse_base_servings);
    let current_scale = *scale_factor.read();
    let current_units = *unit_system.read();

    let allergens = detect_allergens(&parsed.ingredients);
    let swaps = find_swaps_for_ingredients(&parsed.ingredients);
    let is_keeper = recipe_store::is_kitchen_keeper_reactive(&a_tag);
    let scaled_ingredients: Vec<String> = parsed
        .ingredients
        .iter()
        .map(|raw_ing| {
            if raw_ing.starts_with("### ") {
                raw_ing.clone()
            } else {
                let scaled = scale_ingredient_line(raw_ing, current_scale);
                convert_ingredient_line(&scaled, current_units)
            }
        })
        .collect();
    let grocery_diff = if *show_grocery_modal.read() {
        let pantry = kitchen_store::PANTRY_INVENTORY.read();
        let grocery = kitchen_store::GROCERY_LIST.read();
        Some(compute_grocery_diff(&scaled_ingredients, &pantry, &grocery))
    } else {
        None
    };

    let add_timer = use_callback(move |(label, secs): (String, u64)| {
        active_timers.write().push(ActiveKitchenTimer {
            id: crate::utils::generate_option_id(),
            label,
            total_secs: secs,
            remaining_secs: secs,
            running: true,
        });
    });

    // Total non-subheading step count for progress bar & phase heuristics
    let total_action_steps = parsed
        .directions
        .iter()
        .filter(|d| !d.starts_with("### "))
        .count();

    let has_details = parsed.details.prep_time.is_some()
        || parsed.details.cook_time.is_some()
        || parsed.details.total_time.is_some()
        || parsed.details.servings.is_some();

    let recipe_for_export = recipe.clone();
    let parsed_for_export = parsed.clone();
    let handle_download_md = move |_| {
        let md = render_recipe_markdown(&recipe_for_export.metadata, &parsed_for_export);
        let slug = recipe_for_export
            .metadata
            .identifier
            .clone()
            .unwrap_or_else(|| "recipe".to_string());
        match crate::platform::download::save_file(
            &format!("{slug}.md"),
            &md,
            "text/markdown;charset=utf-8",
        ) {
            Ok(_) => toast.success(
                "Recipe exported".to_string(),
                ToastOptions::new()
                    .description("Saved as Markdown.")
                    .duration(Duration::from_secs(2))
                    .permanent(false),
            ),
            Err(e) => toast.error(
                "Export failed".to_string(),
                ToastOptions::new()
                    .description(e)
                    .duration(Duration::from_secs(3))
                    .permanent(false),
            ),
        }
    };

    let current_img_idx = (*hero_index.read()).min(images.len().saturating_sub(1));

    rsx! {
        div { class: "max-w-4xl mx-auto min-w-0 space-y-6 pb-16",
            // Multi-image editorial hero gallery
            if !images.is_empty() {
                div { class: "space-y-2",
                    div { class: "relative w-full aspect-[16/10] sm:aspect-video rounded-2xl overflow-hidden border border-border/60 bg-muted",
                        if let Some(src) = images.get(current_img_idx) {
                            img {
                                src: "{src}",
                                alt: "{title}",
                                class: "w-full h-full object-cover",
                            }
                        }
                        if images.len() > 1 {
                            button {
                                r#type: "button",
                                class: "absolute left-3 top-1/2 -translate-y-1/2 p-2 rounded-full bg-black/55 hover:bg-black/75 text-white cursor-pointer",
                                title: "Previous photo",
                                onclick: {
                                    let total = images.len();
                                    move |_| hero_index.set((current_img_idx + total - 1) % total)
                                },
                                ChevronLeftAlt2Icon { class: "w-4 h-4".to_string() }
                            }
                            button {
                                r#type: "button",
                                class: "absolute right-3 top-1/2 -translate-y-1/2 p-2 rounded-full bg-black/55 hover:bg-black/75 text-white cursor-pointer",
                                title: "Next photo",
                                onclick: {
                                    let total = images.len();
                                    move |_| hero_index.set((current_img_idx + 1) % total)
                                },
                                ChevronRightAlt2Icon { class: "w-4 h-4".to_string() }
                            }
                            span { class: "absolute bottom-3 right-3 px-2.5 py-0.5 rounded-full bg-black/60 backdrop-blur-xs text-white text-xs font-medium",
                                "{current_img_idx + 1} / {images.len()}"
                            }
                        }
                    }
                    if images.len() > 1 {
                        div { class: "flex gap-2 overflow-x-auto pb-1 scrollbar-none",
                            for (i, thumb) in images.iter().enumerate() {
                                button {
                                    key: "thumb-{i}",
                                    r#type: "button",
                                    class: if i == current_img_idx {
                                        "w-16 h-12 rounded-lg overflow-hidden ring-2 ring-primary shrink-0 cursor-pointer"
                                    } else {
                                        "w-16 h-12 rounded-lg overflow-hidden opacity-70 hover:opacity-100 shrink-0 cursor-pointer"
                                    },
                                    onclick: move |_| hero_index.set(i),
                                    img { src: "{thumb}", alt: "", class: "w-full h-full object-cover" }
                                }
                            }
                        }
                    }
                }
            }

            // Title, lineage, chef byline, ratings & unified action bar
            div { class: "space-y-4",
                if let Some(ref forked) = recipe.metadata.forked_from {
                    {
                        let forked_naddr = nostr::nips::nip01::Coordinate::parse(forked)
                            .ok()
                            .and_then(|c| nostr::nips::nip19::ToBech32::to_bech32(&c).ok())
                            .unwrap_or_else(|| forked.clone());
                        rsx! {
                            Link {
                                to: Route::RecipeDetail { naddr: forked_naddr },
                                class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-muted text-muted-foreground hover:text-primary transition",
                                GitForkIcon { class: "w-3.5 h-3.5".to_string() }
                                "Remixed from original recipe →"
                            }
                        }
                    }
                }

                h1 { class: "text-2xl sm:text-4xl font-bold tracking-tight text-foreground",
                    "{title}"
                }

                if let Some(ref sum) = summary {
                    SanitizedMarkdown {
                        content: sum.clone(),
                        class: "text-base text-muted-foreground min-w-0 max-w-full overflow-hidden [overflow-wrap:anywhere] [&_a]:text-primary [&_a]:underline [&_a]:underline-offset-2 [&_a]:[overflow-wrap:anywhere] [&_p]:leading-relaxed [&_p+p]:mt-2".to_string(),
                    }
                }

                div { class: "flex flex-wrap items-center justify-between gap-3",
                    div { class: "flex flex-wrap items-center gap-3",
                        Link {
                            to: Route::RecipeChef { npub: author_pubkey.clone() },
                            class: "hover:opacity-90 transition",
                            AuthorHeader {
                                pubkey: author_pubkey.clone(),
                                name: display_name,
                                picture: profile_picture,
                                avatar_class: "w-8 h-8 rounded-full".to_string(),
                                badge: Some(rsx! { WotAuthorCue { author_pubkey: author_pubkey.clone() } }),
                            }
                        }
                        span { class: "text-xs text-muted-foreground", "{created_at_str}" }
                    }
                    EntityRatingSummary {
                        mark: RatingMark::Recipes,
                        target: a_tag.clone(),
                        target_title: Some(title.clone()),
                        target_event_id: Some(recipe.event.id.to_hex()),
                        target_kind: Some(recipe_store::KIND_RECIPE),
                        target_author_pubkey: Some(author_pubkey.clone()),
                    }
                }

                // Action bar (Cook Mode, Cookbook §15, Grocery Diff, Keeper, Kitchen Soundtrack, Dinner Party, Tools, Print, Markdown, Fork/Edit)
                div { class: "flex flex-wrap items-center gap-2 pt-1 print:hidden",
                    Link {
                        to: Route::RecipeCookMode { naddr: naddr.clone() },
                        class: "inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition shadow-xs",
                        PlayIcon { class: "w-3.5 h-3.5".to_string() }
                        "Cook Mode"
                    }

                    PinSaveButton {
                        content_type: PinContentType::Recipe,
                        reference: PinReference::Coordinate {
                            address: a_tag.clone(),
                            relay_hint: None,
                        },
                        title: Some(title.clone()),
                        image: primary_image.clone(),
                        domain_preset: Some(BoardDomainId::Cookbook),
                        label: Some("Save to Cookbook".to_string()),
                        saved_label: Some("In Cookbook".to_string()),
                    }

                    if has_signer {
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-semibold border border-border bg-background hover:bg-accent text-foreground transition cursor-pointer",
                            title: "Compare ingredients with your Pantry & add missing items to Grocery List",
                            onclick: move |_| {
                                grocery_excluded.set(Vec::new());
                                show_grocery_modal.set(true);
                                if !*kitchen_store::KITCHEN_HYDRATED.peek() {
                                    spawn(async {
                                        kitchen_store::load_my_kitchen().await;
                                    });
                                }
                            },
                            ShoppingBagIcon { class: "w-3.5 h-3.5 text-primary".to_string() }
                            "Add to Grocery"
                        }
                        button {
                            r#type: "button",
                            class: if is_keeper {
                                "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-semibold bg-amber-500/15 text-amber-700 dark:text-amber-300 border border-amber-500/30 transition cursor-pointer"
                            } else {
                                "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-semibold border border-border bg-background hover:bg-accent text-foreground transition cursor-pointer"
                            },
                            title: "Save to your private encrypted Recipe Keepers",
                            onclick: {
                                let coord = a_tag.clone();
                                move |_| {
                                    let coord_inner = coord.clone();
                                    spawn(async move {
                                        match recipe_store::toggle_kitchen_keeper(&coord_inner).await {
                                            Ok(saved) => toast.success(
                                                if saved { "Added to Keepers" } else { "Removed from Keepers" }.to_string(),
                                                ToastOptions::new()
                                                    .duration(Duration::from_secs(2))
                                                    .permanent(false),
                                            ),
                                            Err(e) => toast.error(
                                                "Keepers update failed".to_string(),
                                                ToastOptions::new()
                                                    .description(e)
                                                    .duration(Duration::from_secs(3))
                                                    .permanent(false),
                                            ),
                                        }
                                    });
                                }
                            },
                            BookmarkIcon { class: "w-3.5 h-3.5".to_string(), filled: is_keeper }
                            if is_keeper { "Keeper" } else { "Keep" }
                        }

                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-semibold border border-border bg-background hover:bg-accent text-foreground transition cursor-pointer",
                            onclick: move |_| show_dinner_party.set(true),
                            CalendarDaysIcon { class: "w-3.5 h-3.5 text-primary".to_string() }
                            "Dinner Party"
                        }

                        Link {
                            to: Route::RecipeFork { naddr: naddr.clone() },
                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-semibold border border-border bg-background hover:bg-accent text-foreground transition",
                            if *is_owner.read() {
                                EditSquareIcon { class: "w-3.5 h-3.5".to_string() }
                                "Edit"
                            } else {
                                GitForkIcon { class: "w-3.5 h-3.5".to_string() }
                                "Fork"
                            }
                        }
                    }

                    if let Some(ref sc) = recipe.metadata.soundtrack_coord {
                        KitchenSoundtrackPill { soundtrack_coord: sc.clone() }
                    }

                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-semibold border border-border bg-background hover:bg-accent text-foreground transition cursor-pointer",
                        onclick: move |_| show_tools.set(true),
                        TimerIcon { class: "w-3.5 h-3.5 text-primary".to_string() }
                        "Kitchen Tools"
                    }

                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium border border-border bg-background hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                        title: "Print clean recipe card",
                        onclick: move |_| {
                            #[cfg(feature = "web")]
                            {
                                crate::platform::download::trigger_print();
                            }
                            #[cfg(not(feature = "web"))]
                            {
                                toast.info(
                                    "Use Markdown export to save or print this recipe".to_string(),
                                    ToastOptions::new()
                                        .duration(Duration::from_secs(3))
                                        .permanent(false),
                                );
                            }
                        },
                        PrinterIcon { class: "w-3.5 h-3.5".to_string() }
                        "Print"
                    }

                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium border border-border bg-background hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                        title: "Download Markdown copy",
                        onclick: handle_download_md,
                        DownloadIcon { class: "w-3.5 h-3.5".to_string() }
                        "Markdown"
                    }

                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium border border-border bg-background hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                        onclick: {
                            let naddr_copy = naddr.clone();
                            move |_| {
                                let share_url = format!("nostr:{naddr_copy}");
                                spawn(async move {
                                    if crate::platform::clipboard::copy_to_clipboard(&share_url)
                                        .await
                                        .is_ok()
                                    {
                                        share_copied.set(true);
                                        crate::platform::timer::sleep_ms(1800).await;
                                        share_copied.set(false);
                                    }
                                });
                            }
                        },
                        if *share_copied.read() {
                            CheckIcon { class: "w-3.5 h-3.5 text-emerald-500".to_string() }
                            "Copied"
                        } else {
                            ShareNodesAlt2Icon { class: "w-3.5 h-3.5".to_string() }
                            "Copy Naddr"
                        }
                    }
                }
            }

            // Category tags & Allergen chips
            if !tags.is_empty() || !allergens.is_empty() {
                div { class: "flex flex-wrap items-center gap-2",
                    for tag in tags.iter() {
                        RecipeTagChip { key: "rtag-{tag}", tag: tag.clone() }
                    }
                    for allergen in allergens.iter() {
                        span {
                            key: "alg-{allergen.label()}",
                            class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-[11px] font-medium bg-amber-500/10 text-amber-700 dark:text-amber-300 border border-amber-500/20",
                            AlertTriangleIcon { class: "w-3 h-3".to_string() }
                            "Contains {allergen.label()}"
                        }
                    }
                }
            }

            // Crisp SVG Details strip
            if has_details {
                div { class: "grid grid-cols-2 sm:grid-cols-4 gap-3 p-4 rounded-2xl border border-border/80 bg-card/70",
                    if let Some(ref prep) = parsed.details.prep_time {
                        div { class: "flex items-center gap-2.5",
                            ClockIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                            div {
                                p { class: "text-[11px] text-muted-foreground", "Prep" }
                                p { class: "text-sm font-semibold text-foreground", "{prep}" }
                            }
                        }
                    }
                    if let Some(ref cook) = parsed.details.cook_time {
                        div { class: "flex items-center gap-2.5",
                            TimerIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                            div {
                                p { class: "text-[11px] text-muted-foreground", "Cook" }
                                p { class: "text-sm font-semibold text-foreground", "{cook}" }
                            }
                        }
                    }
                    if let Some(ref total) = parsed.details.total_time {
                        div { class: "flex items-center gap-2.5",
                            ClockIcon { class: "w-4 h-4 text-emerald-500 shrink-0".to_string() }
                            div {
                                p { class: "text-[11px] text-muted-foreground", "Total" }
                                p { class: "text-sm font-semibold text-foreground", "{total}" }
                            }
                        }
                    }
                    if let Some(ref srv) = parsed.details.servings {
                        div { class: "flex items-center gap-2.5",
                            UtensilsIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                            div {
                                p { class: "text-[11px] text-muted-foreground", "Servings" }
                                p { class: "text-sm font-semibold text-foreground",
                                    if let Some(base) = base_servings {
                                        if (current_scale - 1.0).abs() > 1e-4 {
                                            {format!("{:.0} (scaled)", (base * current_scale).round().max(1.0))}
                                        } else {
                                            "{srv}"
                                        }
                                    } else {
                                        "{srv}"
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Chef's notes
            if let Some(ref notes) = parsed.chef_notes {
                div { class: "rounded-2xl border border-border/70 bg-muted/30 p-4 space-y-2 min-w-0 overflow-hidden",
                    h2 { class: "text-sm font-bold text-foreground flex items-center gap-2",
                        ChefHatIcon { class: "w-4 h-4 text-primary".to_string() }
                        "Chef's Notes"
                    }
                    SanitizedMarkdown { content: notes.clone() }
                }
            }

            // Interactive Scaling & Unit Conversion Toolbar
            div { class: "flex flex-wrap items-center justify-between gap-3 p-3 rounded-2xl border border-border/80 bg-card/80 print:hidden",
                div { class: "flex items-center gap-1.5",
                    span { class: "text-xs font-semibold text-muted-foreground mr-1", "Scale:" }
                    for (lbl, factor) in [("½×", 0.5_f64), ("1×", 1.0_f64), ("2×", 2.0_f64), ("3×", 3.0_f64)] {
                        button {
                            key: "sc-{lbl}",
                            r#type: "button",
                            class: if (current_scale - factor).abs() < 1e-4 {
                                "px-2.5 py-1 rounded-full text-xs font-semibold bg-primary text-primary-foreground cursor-pointer"
                            } else {
                                "px-2.5 py-1 rounded-full text-xs font-medium bg-muted text-muted-foreground hover:text-foreground cursor-pointer"
                            },
                            onclick: move |_| scale_factor.set(factor),
                            "{lbl}"
                        }
                    }
                }
                div { class: "flex items-center gap-1.5",
                    span { class: "text-xs font-semibold text-muted-foreground mr-1", "Units:" }
                    for (lbl, sys) in [
                        ("Original", UnitSystem::Original),
                        ("US", UnitSystem::Us),
                        ("Metric", UnitSystem::Metric),
                    ] {
                        button {
                            key: "un-{lbl}",
                            r#type: "button",
                            class: if current_units == sys {
                                "px-2.5 py-1 rounded-full text-xs font-semibold bg-primary text-primary-foreground cursor-pointer"
                            } else {
                                "px-2.5 py-1 rounded-full text-xs font-medium bg-muted text-muted-foreground hover:text-foreground cursor-pointer"
                            },
                            onclick: move |_| unit_system.set(sys),
                            "{lbl}"
                        }
                    }
                }
            }

            // Two-column Ingredients + Directions workspace
            div { class: "grid md:grid-cols-[minmax(16rem,0.9fr)_1.25fr] gap-8",
                // Ingredients column
                div { class: "space-y-4",
                    div { class: "flex items-center justify-between gap-2",
                        h2 { class: "text-lg font-bold text-foreground flex items-center gap-2",
                            UtensilsIcon { class: "w-5 h-5 text-primary".to_string() }
                            "Ingredients"
                        }
                        if !swaps.is_empty() {
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1 text-xs font-semibold text-primary hover:underline cursor-pointer print:hidden",
                                onclick: move |_| show_swaps.toggle(),
                                SparklesIcon { class: "w-3.5 h-3.5".to_string() }
                                if *show_swaps.read() { "Hide Swaps" } else { "Smart Swaps ({swaps.len()})" }
                            }
                        }
                    }

                    if *show_swaps.read() && !swaps.is_empty() {
                        div { class: "rounded-xl border border-primary/25 bg-primary/5 p-3 space-y-2 print:hidden",
                            for swap in swaps.iter() {
                                div { key: "sw-{swap.keyword}", class: "text-xs space-y-0.5",
                                    p { class: "font-semibold capitalize text-foreground",
                                        "{swap.keyword} → {swap.substitute}"
                                    }
                                    p { class: "text-[11px] text-muted-foreground", "{swap.note}" }
                                }
                            }
                        }
                    }

                    ul { class: "space-y-2",
                        for (idx, raw_ing) in parsed.ingredients.iter().enumerate() {
                            if let Some(sub) = raw_ing.strip_prefix("### ") {
                                li {
                                    key: "ing-sub-{idx}",
                                    class: "pt-3 pb-1 text-xs font-bold uppercase tracking-wider text-primary",
                                    "{sub}"
                                }
                            } else {
                                {
                                    let scaled = scale_ingredient_line(raw_ing, current_scale);
                                    let display_ing = convert_ingredient_line(&scaled, current_units);
                                    let checked = checked_ingredients.read().contains(&idx);
                                    rsx! {
                                        li { key: "ing-{idx}", class: "flex items-start gap-2.5",
                                            button {
                                                r#type: "button",
                                                class: if checked {
                                                    "mt-0.5 w-5 h-5 rounded-md border-2 border-primary bg-primary text-primary-foreground flex items-center justify-center shrink-0 cursor-pointer print:hidden"
                                                } else {
                                                    "mt-0.5 w-5 h-5 rounded-md border-2 border-border hover:border-primary flex items-center justify-center shrink-0 cursor-pointer print:hidden"
                                                },
                                                onclick: move |_| {
                                                    let mut list = checked_ingredients.write();
                                                    if list.contains(&idx) {
                                                        list.retain(|&i| i != idx);
                                                    } else {
                                                        list.push(idx);
                                                    }
                                                },
                                                if checked {
                                                    CheckIcon { class: "w-3 h-3".to_string() }
                                                }
                                            }
                                            span {
                                                class: if checked {
                                                    "min-w-0 break-words [overflow-wrap:anywhere] text-sm line-through text-muted-foreground leading-relaxed"
                                                } else {
                                                    "min-w-0 break-words [overflow-wrap:anywhere] text-sm text-foreground leading-relaxed"
                                                },
                                                "{display_ing}"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    if !parsed.equipment.is_empty() {
                        div { class: "pt-4 border-t border-border/60 space-y-2",
                            h3 { class: "text-xs font-bold uppercase tracking-wide text-muted-foreground",
                                "Equipment Needed"
                            }
                            div { class: "flex flex-wrap gap-1.5",
                                for eq in parsed.equipment.iter() {
                                    span {
                                        key: "eq-{eq}",
                                        class: "px-2.5 py-1 rounded-full text-xs bg-muted text-foreground",
                                        "{eq}"
                                    }
                                }
                            }
                        }
                    }
                }

                // Directions column with Phase Badges + Inline Step Timers
                div { class: "space-y-4",
                    div { class: "flex items-center justify-between gap-2",
                        h2 { class: "text-lg font-bold text-foreground flex items-center gap-2",
                            BookOpenIcon { class: "w-5 h-5 text-primary".to_string() }
                            "Directions"
                        }
                        if total_action_steps > 0 && !completed_steps.read().is_empty() {
                            span { class: "text-xs font-semibold text-emerald-600 dark:text-emerald-400",
                                "{completed_steps.read().len()}/{total_action_steps} done"
                            }
                        }
                    }

                    ol { class: "space-y-4",
                        {
                            let mut action_idx = 0usize;
                            rsx! {
                                for (idx, raw_step) in parsed.directions.iter().enumerate() {
                                    if let Some(sub) = raw_step.strip_prefix("### ") {
                                        li {
                                            key: "dir-sub-{idx}",
                                            class: "pt-3 pb-1 text-xs font-bold uppercase tracking-wider text-primary list-none",
                                            "{sub}"
                                        }
                                    } else {
                                        {
                                            let step_num = action_idx + 1;
                                            let phase = classify_step_phase(raw_step, action_idx, total_action_steps);
                                            action_idx += 1;
                                            let step_text = convert_temperatures(raw_step, current_units);
                                            let timers = extract_step_timers(raw_step);
                                            let done = completed_steps.read().contains(&idx);
                                            rsx! {
                                                li { key: "dir-{idx}", class: "flex items-start gap-3.5",
                                                    button {
                                                        r#type: "button",
                                                        class: if done {
                                                            "shrink-0 w-7 h-7 rounded-full bg-emerald-500 text-white text-xs font-bold flex items-center justify-center transition cursor-pointer mt-0.5"
                                                        } else {
                                                            "shrink-0 w-7 h-7 rounded-full bg-primary/15 text-primary hover:bg-primary hover:text-primary-foreground text-xs font-bold flex items-center justify-center transition cursor-pointer mt-0.5"
                                                        },
                                                        title: if done { "Mark incomplete" } else { "Mark step done" },
                                                        onclick: move |_| {
                                                            let mut list = completed_steps.write();
                                                            if list.contains(&idx) {
                                                                list.retain(|&i| i != idx);
                                                            } else {
                                                                list.push(idx);
                                                            }
                                                        },
                                                        if done {
                                                            CheckIcon { class: "w-3.5 h-3.5".to_string() }
                                                        } else {
                                                            "{step_num}"
                                                        }
                                                    }
                                                    div { class: "flex-1 min-w-0 space-y-1.5",
                                                        div { class: "flex items-center gap-1.5 flex-wrap",
                                                            span { class: "px-2 py-0.5 rounded-full text-[10px] font-semibold uppercase tracking-wide bg-muted text-muted-foreground",
                                                                "{phase.label()}"
                                                            }
                                                            for tm in timers.iter() {
                                                                {
                                                                    let lbl = format!("Step {step_num}: {}", tm.label);
                                                                    let secs = tm.seconds;
                                                                    rsx! {
                                                                        button {
                                                                            key: "tm-{idx}-{tm.label}-{secs}",
                                                                            r#type: "button",
                                                                            class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[11px] font-semibold bg-primary/10 text-primary hover:bg-primary/20 transition cursor-pointer print:hidden",
                                                                            title: "Start live countdown timer",
                                                                            onclick: move |_| add_timer.call((lbl.clone(), secs)),
                                                                            TimerIcon { class: "w-3 h-3".to_string() }
                                                                            "{tm.label}"
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                        SanitizedMarkdown {
                                                            content: step_text.clone(),
                                                            class: if done {
                                                                "text-sm text-muted-foreground line-through min-w-0 max-w-full overflow-hidden [overflow-wrap:anywhere] [&_a]:text-primary [&_a]:underline [&_a]:underline-offset-2 [&_a]:[overflow-wrap:anywhere] [&_p]:leading-relaxed [&_p+p]:mt-2".to_string()
                                                            } else {
                                                                "text-sm text-foreground min-w-0 max-w-full overflow-hidden [overflow-wrap:anywhere] [&_a]:text-primary [&_a]:underline [&_a]:underline-offset-2 [&_a]:[overflow-wrap:anywhere] [&_p]:leading-relaxed [&_p+p]:mt-2".to_string()
                                                            },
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
                }
            }

            // Losslessly preserved custom sections & additional resources
            for (heading, body) in parsed.other_sections.iter() {
                section {
                    key: "other-{heading}",
                    class: "rounded-2xl border border-border/70 bg-card p-4 space-y-2 min-w-0 overflow-hidden",
                    h2 { class: "text-base font-bold text-foreground", "{heading}" }
                    SanitizedMarkdown { content: body.clone() }
                }
            }
            if let Some(ref resources) = parsed.additional_resources {
                section { class: "rounded-2xl border border-border/70 bg-muted/30 p-4 space-y-2 min-w-0 overflow-hidden",
                    h2 { class: "text-base font-bold text-foreground flex items-center gap-2",
                        BookOpenIcon { class: "w-4 h-4 text-primary".to_string() }
                        "Additional Resources"
                    }
                    SanitizedMarkdown { content: resources.clone() }
                }
            }

            // Social Kitchen: PlatedBy ("I Made This!"), NIP-A0 Voice Tips, & Star Ratings
            PlatedBySection { recipe: recipe.clone() }
            VoiceKitchenTipsSection { recipe: recipe.clone() }
            section { class: "space-y-3 pt-6 border-t border-border/70",
                h2 { class: "text-lg font-bold text-foreground", "Ratings & Reviews" }
                for _ in std::iter::once(()) {
                    EntityRatingsList {
                        key: "rec-ratings-{a_tag}",
                        mark: RatingMark::Recipes,
                        target: a_tag.clone(),
                    }
                }
            }

            // Floating multi-timer dock
            KitchenTimerDock { timers: active_timers }

            if *show_tools.read() {
                KitchenToolsModal {
                    on_close: move |_| show_tools.set(false),
                    on_add_timer: Some(add_timer),
                }
            }
            if *show_dinner_party.read() {
                HostDinnerPartyModal {
                    recipe_a_tag: a_tag.clone(),
                    recipe_title: title.clone(),
                    on_close: move |_| show_dinner_party.set(false),
                }
            }
            if let Some(diff) = grocery_diff {
                {
                    let selected_to_buy: Vec<String> = diff
                        .to_buy
                        .iter()
                        .filter(|item| !grocery_excluded.read().contains(*item))
                        .cloned()
                        .collect();
                    let selected_count = selected_to_buy.len();
                    let coord_for_add = a_tag.clone();
                    rsx! {
                        Modal {
                            open: true,
                            size: ModalSize::Md,
                            class: "bg-background p-5 mx-4".to_string(),
                            on_close: move |_| show_grocery_modal.set(false),
                            div { class: "space-y-4 max-h-[80vh] overflow-y-auto scrollbar-styled",
                                div { class: "flex items-center justify-between gap-2",
                                    DialogTitle { class: "text-base font-bold flex items-center gap-2",
                                        ShoppingBagIcon { class: "w-5 h-5 text-primary".to_string() }
                                        "Dinner Changes — Add to Grocery"
                                    }
                                    button {
                                        r#type: "button",
                                        class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground cursor-pointer",
                                        onclick: move |_| show_grocery_modal.set(false),
                                        XIcon { class: "w-4 h-4".to_string() }
                                    }
                                }
                                p { class: "text-xs text-muted-foreground",
                                    "Compared against your encrypted Pantry and active Grocery List using your current scaling & units."
                                }

                                if !diff.to_buy.is_empty() {
                                    div { class: "space-y-2",
                                        h3 { class: "text-xs font-bold uppercase tracking-wide text-foreground",
                                            "To Buy ({diff.to_buy.len()})"
                                        }
                                        div { class: "space-y-1.5",
                                            for item in diff.to_buy.iter() {
                                                {
                                                    let item_text = item.clone();
                                                    let checked = !grocery_excluded.read().contains(&item_text);
                                                    rsx! {
                                                        label {
                                                            key: "gdiff-buy-{item_text}",
                                                            class: "flex items-center gap-2.5 px-3 py-2 rounded-xl border border-border/70 bg-card cursor-pointer",
                                                            input {
                                                                r#type: "checkbox",
                                                                checked,
                                                                onchange: move |_| {
                                                                    let mut ex = grocery_excluded.write();
                                                                    if ex.contains(&item_text) {
                                                                        ex.retain(|s| s != &item_text);
                                                                    } else {
                                                                        ex.push(item_text.clone());
                                                                    }
                                                                },
                                                            }
                                                            span { class: "text-xs text-foreground", "{item}" }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                } else {
                                    div { class: "rounded-xl border border-emerald-500/30 bg-emerald-500/10 p-3 text-xs text-emerald-700 dark:text-emerald-300",
                                        "Everything for this recipe is already in your Pantry or on your Grocery List."
                                    }
                                }

                                if !diff.already_in_pantry.is_empty() {
                                    div { class: "space-y-1.5",
                                        h3 { class: "text-xs font-bold uppercase tracking-wide text-emerald-600 dark:text-emerald-400",
                                            "Already in Pantry ({diff.already_in_pantry.len()})"
                                        }
                                        div { class: "flex flex-wrap gap-1.5",
                                            for item in diff.already_in_pantry.iter() {
                                                span {
                                                    key: "gdiff-pantry-{item}",
                                                    class: "px-2.5 py-1 rounded-full text-[11px] bg-emerald-500/10 text-emerald-700 dark:text-emerald-300",
                                                    "{item}"
                                                }
                                            }
                                        }
                                    }
                                }

                                if !diff.already_on_list.is_empty() {
                                    div { class: "space-y-1.5",
                                        h3 { class: "text-xs font-bold uppercase tracking-wide text-muted-foreground",
                                            "Already on Grocery List ({diff.already_on_list.len()})"
                                        }
                                        div { class: "flex flex-wrap gap-1.5",
                                            for item in diff.already_on_list.iter() {
                                                span {
                                                    key: "gdiff-list-{item}",
                                                    class: "px-2.5 py-1 rounded-full text-[11px] bg-muted text-muted-foreground",
                                                    "{item}"
                                                }
                                            }
                                        }
                                    }
                                }

                                div { class: "flex items-center justify-between gap-2 pt-2 border-t border-border/60",
                                    Link {
                                        to: Route::RecipeKitchen {},
                                        class: "text-xs font-semibold text-primary hover:underline",
                                        "Open My Kitchen →"
                                    }
                                    div { class: "flex items-center gap-2",
                                        button {
                                            r#type: "button",
                                            class: "px-3.5 py-1.5 rounded-full text-xs font-medium border border-border hover:bg-accent cursor-pointer",
                                            onclick: move |_| show_grocery_modal.set(false),
                                            "Cancel"
                                        }
                                        button {
                                            r#type: "button",
                                            disabled: selected_count == 0 || *grocery_saving.read(),
                                            class: "px-4 py-1.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                                            onclick: move |_| {
                                                let items_to_add = selected_to_buy.clone();
                                                let coord_val = coord_for_add.clone();
                                                grocery_saving.set(true);
                                                spawn(async move {
                                                    match kitchen_store::add_grocery_items(
                                                        items_to_add,
                                                        Some(coord_val),
                                                    )
                                                    .await
                                                    {
                                                        Ok(n) => {
                                                            show_grocery_modal.set(false);
                                                            toast.success(
                                                                format!("Added {n} item(s) to Grocery List"),
                                                                ToastOptions::new()
                                                                    .duration(Duration::from_secs(2))
                                                                    .permanent(false),
                                                            );
                                                        }
                                                        Err(e) => {
                                                            toast.error(
                                                                "Grocery update failed".to_string(),
                                                                ToastOptions::new()
                                                                    .description(e)
                                                                    .duration(Duration::from_secs(3))
                                                                    .permanent(false),
                                                            );
                                                        }
                                                    }
                                                    grocery_saving.set(false);
                                                });
                                            },
                                            if *grocery_saving.read() {
                                                "Saving…"
                                            } else {
                                                "Add {selected_count} Item(s)"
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
    }
}

/// Skeleton loader for recipe detail
#[component]
pub fn RecipeDetailViewSkeleton() -> Element {
    rsx! {
        div { class: "max-w-4xl mx-auto animate-pulse space-y-6",
            div { class: "w-full aspect-video rounded-2xl bg-muted" }
            div { class: "space-y-3",
                div { class: "h-9 bg-muted rounded w-3/4" }
                div { class: "h-5 bg-muted rounded w-1/2" }
            }
            div { class: "grid md:grid-cols-2 gap-8",
                div { class: "space-y-2.5",
                    for i in 0..6 {
                        div { key: "sk-i-{i}", class: "h-5 bg-muted rounded w-full" }
                    }
                }
                div { class: "space-y-3",
                    for i in 0..4 {
                        div { key: "sk-d-{i}", class: "h-14 bg-muted rounded-xl w-full" }
                    }
                }
            }
        }
    }
}
