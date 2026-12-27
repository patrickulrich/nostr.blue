//! My Kitchen (`/recipes/kitchen`)
//!
//! Encrypted private NIP-78 Grocery List, Pantry Inventory + offline "Cook From My Pantry"
//! recipe matcher, Weekly Meal Plan, and optional BYOK AI Sous Chef / Importer / Nourish tab.
use nostrblue_protocol::CompactSortExt;
use crate::components::icons::{
    ArrowLeftIcon, CalendarDaysIcon, CheckIcon, ChefHatIcon, LockIcon, PlusIcon, ShoppingCartIcon,
    SparklesIcon, TrashBinIcon, UtensilsIcon,
};
use crate::components::PublishQueueIndicator;
use crate::routes::Route;
use crate::stores::kitchen_store::{self, GROCERY_LIST, MEAL_PLAN, PANTRY_INVENTORY};
use crate::stores::nostr_client::HAS_SIGNER;
use crate::stores::recipe_store;
use dioxus::prelude::*;
use nostrblue_protocol::recipes::kitchen::match_pantry_coverage;

const DAYS: &[&str] = &["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const MEALS: &[&str] = &["Breakfast", "Lunch", "Dinner"];

#[component]
pub fn RecipeKitchen() -> Element {
    let mut active_tab = use_signal(|| "Grocery");
    let mut new_grocery = use_signal(String::new);
    let mut new_pantry_name = use_signal(String::new);
    let mut new_pantry_qty = use_signal(String::new);
    let mut meal_day = use_signal(|| "Mon".to_string());
    let mut meal_type = use_signal(|| "Dinner".to_string());
    let mut meal_title = use_signal(String::new);
    #[cfg(feature = "ai_chat")]
    let mut sous_chef_prompt = use_signal(String::new);
    #[cfg(feature = "ai_chat")]
    let mut sous_chef_reply = use_signal(|| None::<String>);
    #[cfg(feature = "ai_chat")]
    let mut sous_chef_busy = use_signal(|| false);
    #[cfg(feature = "ai_chat")]
    let mut sous_chef_err = use_signal(|| None::<String>);

    let has_signer = *HAS_SIGNER.read();

    use_effect(use_reactive(&has_signer, move |signed_in| {
        if signed_in {
            spawn(async {
                kitchen_store::load_my_kitchen().await;
            });
        }
    }));

    let grocery = GROCERY_LIST.read().clone();
    let pantry = PANTRY_INVENTORY.read().clone();
    let plan = MEAL_PLAN.read().clone();
    let kitchen_hydrated = *kitchen_store::KITCHEN_HYDRATED.read();
    let can_edit_grocery = kitchen_hydrated && !grocery.is_read_only_future_schema();
    let can_edit_pantry = kitchen_hydrated && !pantry.is_read_only_future_schema();
    let can_edit_plan = kitchen_hydrated && !plan.is_read_only_future_schema();

    // Offline "Cook From My Pantry" matcher against cached recipes
    let pantry_matches = {
        let mut rows: Vec<(recipe_store::CachedRecipe, u8, usize, usize)> = recipe_store::get_all_cached_recipes()
            .into_iter()
            .filter_map(|rec| {
                let ings = rec.parsed.as_ref()?.ingredients.as_slice();
                let cov = match_pantry_coverage(ings, &pantry);
                (cov.matched_count > 0).then(|| (rec, cov.coverage_percent(), cov.matched_count, cov.total_count))
            })
            .collect();
        rows.sort_compact_by(|a, b| b.1.cmp(&a.1).then_with(|| b.2.cmp(&a.2)));
        rows.truncate(12);
        rows
    };

    rsx! {
        div { class: "min-h-screen",
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top",
                div { class: "max-w-5xl mx-auto h-[52px] px-3 sm:px-5 flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2 min-w-0",
                        Link {
                            to: Route::RecipesHome {},
                            class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition shrink-0",
                            title: "Back to Recipes",
                            ArrowLeftIcon { class: "w-4 h-4".to_string() }
                        }
                        ChefHatIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                        h1 { class: "text-sm sm:text-base font-bold text-foreground truncate",
                            "My Kitchen"
                        }
                        span { class: "hidden sm:inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[10px] font-semibold bg-primary/10 text-primary",
                            LockIcon { class: "w-3 h-3".to_string() }
                            "Encrypted NIP-44"
                        }
                    }
                    PublishQueueIndicator {}
                }
            }

            div { class: "max-w-5xl mx-auto px-3 sm:px-5 py-5 space-y-5",
                if !has_signer {
                    div { class: "text-center py-14 border border-dashed border-border rounded-2xl space-y-2",
                        LockIcon { class: "w-8 h-8 mx-auto text-muted-foreground/40".to_string() }
                        p { class: "text-sm font-semibold text-foreground",
                            "Sign in to sync your encrypted My Kitchen"
                        }
                        p { class: "text-xs text-muted-foreground max-w-md mx-auto",
                            "Your grocery list, pantry inventory, and weekly meal plan stay NIP-44 encrypted on your private relays."
                        }
                    }
                } else {
                    // Navigation pills
                    div { class: "flex gap-1.5 overflow-x-auto pb-1 scrollbar-none",
                        for (id, label) in [
                            ("Grocery", "Grocery List"),
                            ("Pantry", "Pantry & Matches"),
                            ("MealPlan", "Meal Plan"),
                            ("SousChef", "Sous Chef (BYOK)"),
                        ] {
                            button {
                                key: "mktab-{id}",
                                r#type: "button",
                                class: if active_tab() == id {
                                    "px-3.5 py-1.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground whitespace-nowrap cursor-pointer"
                                } else {
                                    "px-3.5 py-1.5 rounded-full text-xs font-medium bg-muted text-muted-foreground hover:text-foreground whitespace-nowrap cursor-pointer"
                                },
                                onclick: move |_| active_tab.set(id),
                                "{label}"
                            }
                        }
                    }

                    if active_tab() == "Grocery" {
                        div { class: "space-y-4",
                            form {
                                class: "flex gap-2",
                                onsubmit: move |e| {
                                    e.prevent_default();
                                    let text = new_grocery.read().trim().to_string();
                                    if text.is_empty() {
                                        return;
                                    }
                                    new_grocery.set(String::new());
                                    spawn(async move {
                                        let _ = kitchen_store::add_grocery_items(vec![text], None).await;
                                    });
                                },
                                input {
                                    class: "flex-1 px-3.5 py-2 text-sm rounded-xl border border-border bg-background",
                                    r#type: "text",
                                    placeholder: "Add grocery item (e.g., 2 lemons, sourdough loaf)…",
                                    value: "{new_grocery}",
                                    oninput: move |e| new_grocery.set(e.value()),
                                }
                                button {
                                    r#type: "submit",
                                    disabled: !can_edit_grocery,
                                    class: "inline-flex items-center gap-1 px-4 py-2 rounded-xl text-xs font-semibold bg-primary text-primary-foreground cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed",
                                    PlusIcon { class: "w-3.5 h-3.5".to_string() }
                                    if kitchen_hydrated { "Add" } else { "Syncing…" }
                                }
                            }
                            if grocery.items.iter().any(|i| i.checked) {
                                div { class: "flex justify-end",
                                    button {
                                        r#type: "button",
                                        disabled: !can_edit_grocery,
                                        class: "text-xs text-muted-foreground hover:text-destructive cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed",
                                        onclick: move |_| {
                                            spawn(async {
                                                let _ = kitchen_store::clear_checked_groceries().await;
                                            });
                                        },
                                        "Clear checked items"
                                    }
                                }
                            }
                            if grocery.items.is_empty() {
                                div { class: "text-center py-10 border border-dashed border-border rounded-2xl space-y-1 text-muted-foreground",
                                    ShoppingCartIcon { class: "w-7 h-7 mx-auto opacity-40".to_string() }
                                    p { class: "text-sm", "Your grocery list is empty." }
                                }
                            } else {
                                div { class: "space-y-2",
                                    for item in grocery.items.iter() {
                                        {
                                            let id_t = item.id.clone();
                                            let id_d = item.id.clone();
                                            let checked = item.checked;
                                            rsx! {
                                                div {
                                                    key: "gr-{item.id}",
                                                    class: "flex items-center justify-between gap-2 p-3 rounded-xl border border-border/80 bg-card",
                                                    button {
                                                        r#type: "button",
                                                        class: "flex items-center gap-2.5 min-w-0 flex-1 text-left cursor-pointer",
                                                        onclick: move |_| {
                                                            let id_inner = id_t.clone();
                                                            spawn(async move {
                                                                let _ = kitchen_store::toggle_grocery_item(&id_inner).await;
                                                            });
                                                        },
                                                        span {
                                                            class: if checked {
                                                                "w-5 h-5 rounded-md bg-primary text-primary-foreground flex items-center justify-center shrink-0"
                                                            } else {
                                                                "w-5 h-5 rounded-md border-2 border-border shrink-0"
                                                            },
                                                            if checked {
                                                                CheckIcon { class: "w-3 h-3".to_string() }
                                                            }
                                                        }
                                                        span {
                                                            class: if checked {
                                                                "text-sm line-through text-muted-foreground truncate"
                                                            } else {
                                                                "text-sm text-foreground truncate"
                                                            },
                                                            "{item.text}"
                                                        }
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        class: "p-1.5 rounded-full hover:bg-destructive/10 text-muted-foreground hover:text-destructive cursor-pointer",
                                                        onclick: move |_| {
                                                            let id_inner = id_d.clone();
                                                            spawn(async move {
                                                                let _ = kitchen_store::remove_grocery_item(&id_inner).await;
                                                            });
                                                        },
                                                        TrashBinIcon { class: "w-3.5 h-3.5".to_string() }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    } else if active_tab() == "Pantry" {
                        div { class: "grid lg:grid-cols-2 gap-6",
                            div { class: "space-y-4",
                                h2 { class: "text-sm font-bold uppercase tracking-wide text-muted-foreground",
                                    "What's in My Pantry"
                                }
                                form {
                                    class: "flex gap-2",
                                    onsubmit: move |e| {
                                        e.prevent_default();
                                        let name = new_pantry_name.read().trim().to_string();
                                        let qty = new_pantry_qty.read().trim().to_string();
                                        if name.is_empty() {
                                            return;
                                        }
                                        new_pantry_name.set(String::new());
                                        new_pantry_qty.set(String::new());
                                        spawn(async move {
                                            let _ = kitchen_store::add_pantry_item(
                                                name,
                                                (!qty.is_empty()).then_some(qty),
                                            )
                                            .await;
                                        });
                                    },
                                    input {
                                        class: "flex-1 px-3 py-2 text-sm rounded-xl border border-border bg-background",
                                        r#type: "text",
                                        placeholder: "Ingredient (olive oil, garlic, rice…)",
                                        value: "{new_pantry_name}",
                                        oninput: move |e| new_pantry_name.set(e.value()),
                                    }
                                    input {
                                        class: "w-24 px-2.5 py-2 text-sm rounded-xl border border-border bg-background",
                                        r#type: "text",
                                        placeholder: "Qty",
                                        value: "{new_pantry_qty}",
                                        oninput: move |e| new_pantry_qty.set(e.value()),
                                    }
                                    button {
                                        r#type: "submit",
                                        disabled: !can_edit_pantry,
                                        class: "px-3.5 py-2 rounded-xl text-xs font-semibold bg-primary text-primary-foreground cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed",
                                        if kitchen_hydrated { "Add" } else { "Syncing…" }
                                    }
                                }
                                if pantry.items.is_empty() {
                                    p { class: "text-xs text-muted-foreground italic",
                                        "Stock a few staples here to unlock instant \"Cook From My Pantry\" matching."
                                    }
                                } else {
                                    div { class: "flex flex-wrap gap-2",
                                        for item in pantry.items.iter() {
                                            {
                                                let pid = item.id.clone();
                                                rsx! {
                                                    span {
                                                        key: "pan-{item.id}",
                                                        class: "inline-flex items-center gap-1.5 px-3 py-1 rounded-full bg-card border border-border text-xs font-medium",
                                                        span { "{item.name}" }
                                                        if let Some(ref q) = item.quantity {
                                                            span { class: "text-muted-foreground", "({q})" }
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            class: "text-muted-foreground hover:text-destructive cursor-pointer",
                                                            onclick: move |_| {
                                                                let id_inner = pid.clone();
                                                                spawn(async move {
                                                                    let _ = kitchen_store::remove_pantry_item(&id_inner).await;
                                                                });
                                                            },
                                                            "×"
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            div { class: "space-y-3",
                                h2 { class: "text-sm font-bold uppercase tracking-wide text-muted-foreground flex items-center gap-1.5",
                                    UtensilsIcon { class: "w-4 h-4 text-primary".to_string() }
                                    "Cook From My Pantry"
                                }
                                if pantry_matches.is_empty() {
                                    p { class: "text-xs text-muted-foreground",
                                        "Browse /recipes and add items to your pantry to see high-coverage matches here."
                                    }
                                } else {
                                    div { class: "space-y-2",
                                        for (rec, pct, matched, total) in pantry_matches.iter() {
                                            Link {
                                                key: "pm-{rec.naddr}",
                                                to: Route::RecipeDetail { naddr: rec.naddr.clone() },
                                                class: "flex items-center justify-between gap-3 p-3 rounded-xl border border-border/80 bg-card hover:border-primary/40 transition",
                                                div { class: "min-w-0",
                                                    p { class: "text-sm font-semibold text-foreground truncate",
                                                        "{rec.metadata.title}"
                                                    }
                                                    p { class: "text-[11px] text-muted-foreground",
                                                        "{matched}/{total} ingredients stocked"
                                                    }
                                                }
                                                span { class: "px-2.5 py-1 rounded-full text-xs font-bold bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 shrink-0",
                                                    "{pct}%"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    } else if active_tab() == "MealPlan" {
                        div { class: "space-y-4",
                            form {
                                class: "grid sm:grid-cols-[6rem_8rem_1fr_auto] gap-2",
                                onsubmit: move |e| {
                                    e.prevent_default();
                                    let t = meal_title.read().trim().to_string();
                                    if t.is_empty() {
                                        return;
                                    }
                                    let d = meal_day.read().clone();
                                    let m = meal_type.read().clone();
                                    meal_title.set(String::new());
                                    spawn(async move {
                                        let _ = kitchen_store::add_meal_plan_slot(d, m, t, None, None).await;
                                    });
                                },
                                select {
                                    class: "px-2.5 py-2 text-sm rounded-xl border border-border bg-background",
                                    value: "{meal_day}",
                                    onchange: move |e| meal_day.set(e.value()),
                                    for d in DAYS {
                                        option { value: *d, "{d}" }
                                    }
                                }
                                select {
                                    class: "px-2.5 py-2 text-sm rounded-xl border border-border bg-background",
                                    value: "{meal_type}",
                                    onchange: move |e| meal_type.set(e.value()),
                                    for m in MEALS {
                                        option { value: *m, "{m}" }
                                    }
                                }
                                input {
                                    class: "px-3 py-2 text-sm rounded-xl border border-border bg-background",
                                    r#type: "text",
                                    placeholder: "Planned dish…",
                                    value: "{meal_title}",
                                    oninput: move |e| meal_title.set(e.value()),
                                }
                                button {
                                    r#type: "submit",
                                    disabled: !can_edit_plan,
                                    class: "px-4 py-2 rounded-xl text-xs font-semibold bg-primary text-primary-foreground cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed",
                                    if kitchen_hydrated { "Plan" } else { "Syncing…" }
                                }
                            }
                            div { class: "grid sm:grid-cols-2 lg:grid-cols-3 gap-3",
                                for day in DAYS {
                                    {
                                        let day_slots: Vec<_> = plan
                                            .slots
                                            .iter()
                                            .filter(|s| s.day == *day)
                                            .cloned()
                                            .collect();
                                        rsx! {
                                            div {
                                                key: "mp-{day}",
                                                class: "rounded-2xl border border-border/80 bg-card p-3.5 space-y-2",
                                                div { class: "flex items-center gap-1.5 text-xs font-bold text-foreground",
                                                    CalendarDaysIcon { class: "w-3.5 h-3.5 text-primary".to_string() }
                                                    "{day}"
                                                }
                                                if day_slots.is_empty() {
                                                    p { class: "text-[11px] text-muted-foreground italic", "Open" }
                                                } else {
                                                    for slot in day_slots {
                                                        {
                                                            let sid = slot.id.clone();
                                                            rsx! {
                                                                div {
                                                                    key: "{slot.id}",
                                                                    class: "flex items-center justify-between gap-2 p-2 rounded-lg bg-muted/50 text-xs",
                                                                    div { class: "min-w-0",
                                                                        span { class: "text-[10px] font-semibold uppercase text-primary block",
                                                                            "{slot.meal}"
                                                                        }
                                                                        span { class: "text-foreground truncate block", "{slot.title}" }
                                                                    }
                                                                    button {
                                                                        r#type: "button",
                                                                        class: "text-muted-foreground hover:text-destructive cursor-pointer",
                                                                        onclick: move |_| {
                                                                            let id_inner = sid.clone();
                                                                            spawn(async move {
                                                                                let _ = kitchen_store::remove_meal_plan_slot(&id_inner).await;
                                                                            });
                                                                        },
                                                                        TrashBinIcon { class: "w-3.5 h-3.5".to_string() }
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
                    } else {
                        // BYOK AI Sous Chef / Recipe Importer / Nourish
                        div { class: "rounded-2xl border border-border bg-card p-5 space-y-4",
                            div { class: "flex items-center gap-2",
                                SparklesIcon { class: "w-5 h-5 text-primary".to_string() }
                                h2 { class: "text-base font-bold text-foreground",
                                    "BYOK Sous Chef, Nourish & Importer"
                                }
                            }
                            p { class: "text-xs text-muted-foreground",
                                "Uses your own configured AI provider from Settings → AI (zero platform fees or subscriptions). Ask for pantry dinner ideas, paste raw text to format into Nostr Recipe Markdown, or request a nutrition/flavor breakdown."
                            }
                            {
                                #[cfg(feature = "ai_chat")]
                                {
                                    let pantry_names: Vec<String> =
                                        pantry.items.iter().map(|i| i.name.clone()).collect();
                                    rsx! {
                                        div { class: "flex flex-wrap gap-1.5",
                                            button {
                                                r#type: "button",
                                                class: "px-3 py-1 rounded-full text-xs bg-muted hover:bg-accent cursor-pointer",
                                                onclick: {
                                                    let pnames = pantry_names.join(", ");
                                                    move |_| {
                                                        sous_chef_prompt.set(format!(
                                                            "Suggest 3 quick weeknight dinners using my pantry staples: {}",
                                                            if pnames.is_empty() { "garlic, olive oil, pasta, eggs, tomatoes" } else { &pnames }
                                                        ));
                                                    }
                                                },
                                                "Cook From My Pantry"
                                            }
                                            button {
                                                r#type: "button",
                                                class: "px-3 py-1 rounded-full text-xs bg-muted hover:bg-accent cursor-pointer",
                                                onclick: move |_| {
                                                    sous_chef_prompt.set(
                                                        "Format the following rough recipe into clean ## Details, ## Ingredients, and ## Directions Markdown:\n\n".to_string()
                                                    );
                                                },
                                                "Format Raw Recipe"
                                            }
                                        }
                                        textarea {
                                            class: "w-full px-3.5 py-2.5 text-sm rounded-xl border border-border bg-background resize-y",
                                            rows: "4",
                                            placeholder: "Ask Sous Chef anything about cooking, nutrition, substitutions, or paste a raw recipe…",
                                            value: "{sous_chef_prompt}",
                                            oninput: move |e| sous_chef_prompt.set(e.value()),
                                        }
                                        if let Some(ref err) = *sous_chef_err.read() {
                                            p { class: "text-xs text-destructive", "{err}" }
                                        }
                                        button {
                                            r#type: "button",
                                            disabled: *sous_chef_busy.read() || sous_chef_prompt.read().trim().is_empty(),
                                            class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-full text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                                            onclick: move |_| {
                                                let prompt = sous_chef_prompt.read().clone();
                                                sous_chef_busy.set(true);
                                                sous_chef_err.set(None);
                                                spawn(async move {
                                                    let res = kitchen_store::ask_sous_chef(
                                                        "You are a concise, practical culinary Sous Chef helping a home cook format Nostr recipes, estimate nutrition/flavor notes, and cook from their pantry.",
                                                        &prompt,
                                                    )
                                                    .await;
                                                    sous_chef_busy.set(false);
                                                    match res {
                                                        Ok(txt) => sous_chef_reply.set(Some(txt)),
                                                        Err(e) => sous_chef_err.set(Some(e)),
                                                    }
                                                });
                                            },
                                            SparklesIcon { class: "w-3.5 h-3.5".to_string() }
                                            if *sous_chef_busy.read() { "Thinking…" } else { "Ask Sous Chef" }
                                        }
                                        if let Some(ref answer) = *sous_chef_reply.read() {
                                            div { class: "rounded-xl border border-border bg-muted/30 p-4 text-sm whitespace-pre-wrap leading-relaxed",
                                                "{answer}"
                                            }
                                        }
                                    }
                                }
                                #[cfg(not(feature = "ai_chat"))]
                                {
                                    rsx! {
                                        p { class: "text-xs text-muted-foreground",
                                            "AI features are disabled in this lean build."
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
