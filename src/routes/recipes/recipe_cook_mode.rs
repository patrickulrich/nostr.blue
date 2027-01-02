//! Dedicated Distraction-Free Cook Mode (`/recipes/cook/:naddr`)
//!
//! Counter-readable typography, Prep → Cook phase switching, giant Previous/Next touch controls,
//! 1-tap inline step timers docked at the bottom, Kitchen Soundtrack bar, optional Web Wake Lock
//! & Web Speech Read-Aloud TTS, and completion End Card.
use crate::components::icons::{
    ArrowLeftIcon, CheckCircleIcon, ChefHatIcon, ChevronLeftAlt2Icon, ChevronRightAlt2Icon,
    SparklesIcon, SunIcon, TimerIcon, UtensilsIcon, VolumeIcon,
};
use crate::components::recipe::kitchen_tools::{ActiveKitchenTimer, KitchenTimerDock};
use crate::components::recipe::social_kitchen::KitchenSoundtrackPill;
use crate::components::ClientInitializing;
use crate::hooks::{use_nostr_resource_public_for, NostrResourceState};
use crate::routes::Route;
use crate::stores::recipe_store;
use dioxus::prelude::*;
use nostrblue_protocol::recipes::phases::{classify_step_phase, extract_step_timers};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum CookStage {
    #[default]
    Prep,
    Cook,
    Done,
}

#[component]
pub fn RecipeCookMode(naddr: String) -> Element {
    let recipe_res = use_nostr_resource_public_for(&naddr, |addr: String| async move {
        match recipe_store::fetch_recipe_by_naddr(&addr).await {
            Ok(Some(r)) => Ok(r),
            Ok(None) => Err("Recipe not found".to_string()),
            Err(e) => Err(e),
        }
    });

    let mut stage = use_signal(|| CookStage::Prep);
    let mut step_index = use_signal(|| 0usize);
    let mut checked_prep = use_signal(Vec::<usize>::new);
    let mut wake_lock_on = use_signal(|| false);
    let mut wake_lock_supported = use_signal(|| false);
    let mut wake_lock_error = use_signal(|| Option::<String>::None);
    let mut tts_supported = use_signal(|| false);
    let mut tts_speaking = use_signal(|| false);
    let mut active_timers = use_signal(Vec::<ActiveKitchenTimer>::new);

    use_effect(move || {
        spawn(async move {
            wake_lock_supported.set(crate::platform::wake_lock::is_supported().await);
            tts_supported.set(crate::platform::tts::is_supported().await);
        });
    });

    use_drop(move || {
        crate::platform::wake_lock::release_sync();
        crate::platform::tts::stop();
    });

    let add_timer = use_callback(move |(label, secs): (String, u64)| {
        active_timers.write().push(ActiveKitchenTimer {
            id: crate::utils::generate_option_id(),
            label,
            total_secs: secs,
            remaining_secs: secs,
            running: true,
        });
    });

    let toggle_wake_lock = move |_| {
        let want_on = !*wake_lock_on.peek();
        wake_lock_error.set(None);
        spawn(async move {
            match crate::platform::wake_lock::set_keep_screen_on(want_on).await {
                Ok(active) => {
                    wake_lock_on.set(active);
                    wake_lock_error.set(None);
                }
                Err(err) => {
                    wake_lock_on.set(false);
                    wake_lock_error.set(Some(err));
                }
            }
        });
    };

    let state = recipe_res.state();
    let header_title = match &*state.read() {
        NostrResourceState::Loaded(r) => r.metadata.title.clone(),
        _ => "Cook Mode".to_string(),
    };

    rsx! {
        div { class: "min-h-dvh flex flex-col bg-background",
            header { class: "sticky top-0 z-20 bg-background/90 backdrop-blur-md border-b border-border/70 pt-safe-top",
                div { class: "max-w-3xl mx-auto h-[52px] px-3 sm:px-5 flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2 min-w-0",
                        Link {
                            to: Route::RecipeDetail { naddr: naddr.clone() },
                            class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition shrink-0",
                            title: "Exit Cook Mode",
                            ArrowLeftIcon { class: "w-4 h-4".to_string() }
                        }
                        ChefHatIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                        span { class: "text-sm sm:text-base font-bold text-foreground truncate",
                            "{header_title}"
                        }
                    }

                    div { class: "flex items-center gap-1.5 shrink-0",
                        if let NostrResourceState::Loaded(r) = &*state.read()
                            && let Some(ref sc) = r.metadata.soundtrack_coord
                        {
                            KitchenSoundtrackPill { soundtrack_coord: sc.clone() }
                        }
                        if *wake_lock_supported.read() {
                            button {
                                r#type: "button",
                                class: if *wake_lock_on.read() {
                                    "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-full text-xs font-semibold bg-amber-500/15 text-amber-700 dark:text-amber-300 border border-amber-500/30 cursor-pointer"
                                } else {
                                    "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-full text-xs font-medium border border-border text-muted-foreground hover:text-foreground cursor-pointer"
                                },
                                title: "Keep screen awake while cooking",
                                onclick: toggle_wake_lock,
                                SunIcon { class: "w-3.5 h-3.5".to_string() }
                                span { class: "hidden sm:inline",
                                    if *wake_lock_on.read() { "Awake On" } else { "Stay Awake" }
                                }
                            }
                        }
                    }
                }
            }

            div { class: "flex-1 max-w-3xl w-full mx-auto px-4 py-6 flex flex-col gap-6",
                if let Some(err) = wake_lock_error.read().as_ref() {
                    div {
                        role: "status",
                        class: "px-3.5 py-2 rounded-xl border border-amber-500/30 bg-amber-500/10 text-xs text-amber-700 dark:text-amber-300 flex items-center justify-between gap-2",
                        span { "{err}" }
                        button {
                            r#type: "button",
                            class: "font-semibold hover:underline cursor-pointer",
                            onclick: move |_| wake_lock_error.set(None),
                            "Dismiss"
                        }
                    }
                }
                match &*state.read() {
                    NostrResourceState::Initializing | NostrResourceState::AuthRequired | NostrResourceState::Loading => rsx! {
                        ClientInitializing {}
                    },
                    NostrResourceState::Error(e) => rsx! {
                        div { class: "text-center py-14 space-y-3",
                            p { class: "text-destructive text-sm", "{e}" }
                            Link {
                                to: Route::RecipesHome {},
                                class: "text-primary text-sm hover:underline",
                                "Back to Recipes"
                            }
                        }
                    },
                    NostrResourceState::Loaded(r) => {
                        let parsed = r.parsed.clone().unwrap_or_else(|| {
                            nostrblue_protocol::recipes::recipe::parse_recipe_lenient(&r.event.content)
                        });
                        let ingredient_count = parsed
                            .ingredients
                            .iter()
                            .filter(|i| !i.starts_with("### "))
                            .count();
                        let action_steps: Vec<String> = parsed
                            .directions
                            .iter()
                            .filter(|d| !d.starts_with("### "))
                            .cloned()
                            .collect();
                        let total_steps = action_steps.len();
                        let cur_idx = (*step_index.read()).min(total_steps.saturating_sub(1));
                        let cur_stage = *stage.read();

                        rsx! {
                            // Stage switch bar
                            div { class: "flex items-center justify-center gap-2",
                                button {
                                    r#type: "button",
                                    class: if cur_stage == CookStage::Prep {
                                        "inline-flex items-center gap-1.5 px-4 py-2 rounded-full text-sm font-semibold bg-primary text-primary-foreground cursor-pointer"
                                    } else {
                                        "inline-flex items-center gap-1.5 px-4 py-2 rounded-full text-sm font-medium bg-muted text-muted-foreground hover:text-foreground cursor-pointer"
                                    },
                                    onclick: move |_| {
                                        crate::platform::tts::stop();
                                        tts_speaking.set(false);
                                        stage.set(CookStage::Prep);
                                    },
                                    UtensilsIcon { class: "w-4 h-4".to_string() }
                                    "1. Mise en Place ({ingredient_count})"
                                }
                                button {
                                    r#type: "button",
                                    class: if cur_stage == CookStage::Cook {
                                        "inline-flex items-center gap-1.5 px-4 py-2 rounded-full text-sm font-semibold bg-primary text-primary-foreground cursor-pointer"
                                    } else {
                                        "inline-flex items-center gap-1.5 px-4 py-2 rounded-full text-sm font-medium bg-muted text-muted-foreground hover:text-foreground cursor-pointer"
                                    },
                                    onclick: move |_| {
                                        crate::platform::tts::stop();
                                        tts_speaking.set(false);
                                        stage.set(CookStage::Cook);
                                    },
                                    ChefHatIcon { class: "w-4 h-4".to_string() }
                                    "2. Cook ({total_steps} steps)"
                                }
                            }

                            if cur_stage == CookStage::Prep {
                                div { class: "rounded-3xl border border-border bg-card p-6 space-y-5 flex-1",
                                    h2 { class: "text-xl font-bold text-foreground",
                                        "Gather & Prep Ingredients"
                                    }
                                    ul { class: "space-y-3",
                                        for (idx, ing) in parsed.ingredients.iter().enumerate() {
                                            if let Some(sub) = ing.strip_prefix("### ") {
                                                li { key: "cp-sub-{idx}", class: "pt-2 text-xs font-bold uppercase tracking-wider text-primary", "{sub}" }
                                            } else {
                                                {
                                                    let checked = checked_prep.read().contains(&idx);
                                                    rsx! {
                                                        li {
                                                            key: "cp-{idx}",
                                                            class: "flex items-center gap-3 p-3 rounded-2xl border border-border/70 bg-background hover:border-primary/40 cursor-pointer transition",
                                                            onclick: move |_| {
                                                                let mut list = checked_prep.write();
                                                                if list.contains(&idx) {
                                                                    list.retain(|&x| x != idx);
                                                                } else {
                                                                    list.push(idx);
                                                                }
                                                            },
                                                            CheckCircleIcon {
                                                                class: if checked { "w-6 h-6 text-emerald-500 shrink-0".to_string() } else { "w-6 h-6 text-muted-foreground/35 shrink-0".to_string() },
                                                            }
                                                            span {
                                                                class: if checked {
                                                                    "text-lg line-through text-muted-foreground"
                                                                } else {
                                                                    "text-lg font-medium text-foreground"
                                                                },
                                                                "{ing}"
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    div { class: "pt-4 flex justify-end",
                                        button {
                                            r#type: "button",
                                            class: "inline-flex items-center gap-2 px-6 py-3 rounded-full text-base font-bold bg-primary text-primary-foreground hover:bg-primary/90 cursor-pointer",
                                            onclick: move |_| {
                                                step_index.set(0);
                                                stage.set(CookStage::Cook);
                                            },
                                            "Start Cooking"
                                            ChevronRightAlt2Icon { class: "w-5 h-5".to_string() }
                                        }
                                    }
                                }
                            } else if cur_stage == CookStage::Cook {
                                if let Some(step_text) = action_steps.get(cur_idx) {
                                    {
                                        let phase = classify_step_phase(step_text, cur_idx, total_steps);
                                        let timers = extract_step_timers(step_text);
                                        let pct = ((cur_idx + 1) as f64 / total_steps.max(1) as f64 * 100.0).round() as u32;
                                        #[allow(unused_variables)]
                                        let text_for_tts = step_text.clone();
                                        rsx! {
                                            div { class: "rounded-3xl border border-border bg-card p-6 sm:p-8 flex-1 flex flex-col justify-between gap-6",
                                                div { class: "space-y-5",
                                                    div { class: "space-y-2",
                                                        div { class: "flex items-center justify-between gap-2 text-xs",
                                                            span { class: "px-3 py-1 rounded-full font-bold uppercase tracking-wider bg-primary/15 text-primary",
                                                                "Step {cur_idx + 1} of {total_steps} · {phase.label()}"
                                                            }
                                                            if *tts_supported.read() {
                                                                div { class: "flex items-center gap-1.5",
                                                                    button {
                                                                        r#type: "button",
                                                                        class: "inline-flex items-center gap-1 px-3 py-1 rounded-full border border-border hover:bg-accent text-foreground font-medium cursor-pointer",
                                                                        title: "Read step aloud",
                                                                        onclick: move |_| {
                                                                            let text = text_for_tts.clone();
                                                                            tts_speaking.set(true);
                                                                            spawn(async move {
                                                                                let _ = crate::platform::tts::speak_and_wait(&text).await;
                                                                                tts_speaking.set(false);
                                                                            });
                                                                        },
                                                                        VolumeIcon { class: "w-3.5 h-3.5".to_string() }
                                                                        "Read Aloud"
                                                                    }
                                                                    if *tts_speaking.read() {
                                                                        button {
                                                                            r#type: "button",
                                                                            class: "inline-flex items-center px-2.5 py-1 rounded-full border border-border hover:bg-accent text-muted-foreground hover:text-foreground font-medium cursor-pointer",
                                                                            title: "Stop reading aloud",
                                                                            onclick: move |_| {
                                                                                crate::platform::tts::stop();
                                                                                tts_speaking.set(false);
                                                                            },
                                                                            "Stop"
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                        div { class: "w-full h-2 rounded-full bg-muted overflow-hidden",
                                                            div { class: "h-full bg-primary transition-all duration-300", style: "width: {pct}%" }
                                                        }
                                                    }

                                                    crate::components::SanitizedMarkdown {
                                                        content: step_text.clone(),
                                                        class: "text-xl sm:text-2xl font-medium text-foreground min-w-0 max-w-full overflow-hidden [overflow-wrap:anywhere] [&_a]:text-primary [&_a]:underline [&_a]:underline-offset-2 [&_a]:[overflow-wrap:anywhere] [&_p]:leading-relaxed [&_p+p]:mt-3".to_string(),
                                                    }

                                                    if !timers.is_empty() {
                                                        div { class: "flex flex-wrap gap-2 pt-2",
                                                            for tm in timers.iter() {
                                                                {
                                                                    let lbl = format!("Step {}: {}", cur_idx + 1, tm.label);
                                                                    let secs = tm.seconds;
                                                                    rsx! {
                                                                        button {
                                                                            key: "cm-tm-{tm.label}-{secs}",
                                                                            r#type: "button",
                                                                            class: "inline-flex items-center gap-2 px-4 py-2 rounded-full text-sm font-semibold bg-primary/15 text-primary hover:bg-primary/25 transition cursor-pointer",
                                                                            onclick: move |_| add_timer.call((lbl.clone(), secs)),
                                                                            TimerIcon { class: "w-4 h-4".to_string() }
                                                                            "Start {tm.label} Timer"
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }

                                                // Giant kitchen-counter touch controls
                                                div { class: "flex items-center justify-between gap-3 pt-4 border-t border-border/60",
                                                    button {
                                                        r#type: "button",
                                                        disabled: cur_idx == 0,
                                                        class: "inline-flex items-center gap-2 px-5 py-3 rounded-full text-sm font-semibold border border-border bg-background hover:bg-accent disabled:opacity-40 cursor-pointer",
                                                        onclick: move |_| {
                                                            crate::platform::tts::stop();
                                                            tts_speaking.set(false);
                                                            step_index.set(cur_idx.saturating_sub(1));
                                                        },
                                                        ChevronLeftAlt2Icon { class: "w-4 h-4".to_string() }
                                                        "Previous"
                                                    }
                                                    if cur_idx + 1 < total_steps {
                                                        button {
                                                            r#type: "button",
                                                            class: "inline-flex items-center gap-2 px-7 py-3 rounded-full text-sm font-bold bg-primary text-primary-foreground hover:bg-primary/90 cursor-pointer",
                                                            onclick: move |_| {
                                                                crate::platform::tts::stop();
                                                                tts_speaking.set(false);
                                                                step_index.set(cur_idx + 1);
                                                            },
                                                            "Next Step"
                                                            ChevronRightAlt2Icon { class: "w-4 h-4".to_string() }
                                                        }
                                                    } else {
                                                        button {
                                                            r#type: "button",
                                                            class: "inline-flex items-center gap-2 px-7 py-3 rounded-full text-sm font-bold bg-emerald-600 text-white hover:bg-emerald-700 cursor-pointer",
                                                            onclick: move |_| {
                                                                crate::platform::tts::stop();
                                                                tts_speaking.set(false);
                                                                stage.set(CookStage::Done);
                                                            },
                                                            CheckCircleIcon { class: "w-4 h-4".to_string() }
                                                            "Finish Dish"
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                } else {
                                    div { class: "rounded-3xl border border-border bg-card p-8 text-center space-y-4 my-auto",
                                        p { class: "text-base font-semibold text-foreground",
                                            "No cooking steps listed for this recipe."
                                        }
                                        button {
                                            r#type: "button",
                                            class: "px-5 py-2.5 rounded-full text-sm font-semibold border border-border hover:bg-accent cursor-pointer",
                                            onclick: move |_| stage.set(CookStage::Prep),
                                            "Back to Ingredients"
                                        }
                                    }
                                }
                            } else {
                                // Celebration End Card
                                div { class: "rounded-3xl border border-emerald-500/30 bg-card p-8 text-center space-y-5 my-auto",
                                    div { class: "w-16 h-16 mx-auto rounded-full bg-emerald-500/15 text-emerald-600 flex items-center justify-center",
                                        SparklesIcon { class: "w-8 h-8".to_string() }
                                    }
                                    h2 { class: "text-2xl font-bold text-foreground",
                                        "Bon Appétit!"
                                    }
                                    p { class: "text-sm text-muted-foreground max-w-md mx-auto",
                                        "You finished cooking {r.metadata.title}. Share a dish photo or rate the recipe back on the recipe page."
                                    }
                                    div { class: "flex flex-wrap items-center justify-center gap-3 pt-2",
                                        Link {
                                            to: Route::RecipeDetail { naddr: naddr.clone() },
                                            class: "px-6 py-2.5 rounded-full text-sm font-bold bg-primary text-primary-foreground hover:bg-primary/90 transition",
                                            "Rate & Share Plate"
                                        }
                                        button {
                                            r#type: "button",
                                            class: "px-5 py-2.5 rounded-full text-sm font-semibold border border-border hover:bg-accent cursor-pointer",
                                            onclick: move |_| {
                                                step_index.set(0);
                                                stage.set(CookStage::Cook);
                                            },
                                            "Review Steps"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            KitchenTimerDock { timers: active_timers }
        }
    }
}
