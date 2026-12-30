//! Workouts Hub (`/workouts`, NIP-101e kind `1301`).
//!
//! Combines a private, local-first **My Fitness** insights dashboard (weekly
//! goal rings, rest-day-safe weekly streak, 12-week stacked trend chart,
//! 18-week consistency heatmap, weekday/daypart patterns, 4-week activity mix,
//! personal records, and unified Nostr + Android Health Connect log) with a
//! paginated community **Feed** (`Following | Global`, `WotTogglePill`,
//! activity-type filter pills, and viewport-batched engagement hydration).

use nostrblue_protocol::CompactSortExt;
use crate::components::icons::{DumbbellIcon, FlameIcon, HeartPulseIcon, RefreshIcon};
use crate::components::workout::{
    ActivityMixCard, ConsistencyHeatmap, ExerciseTypeIcon, FitnessGoalsModal, GoalRingsCard,
    PersonalRecordsCard, RecentTrainingLog, TrainingPatternsCard, WeeklyTrendChart,
};
use crate::components::workout::units::{self, WorkoutUnits};
use crate::components::{
    ClientInitializing, LoadMoreNotice, WorkoutCard, WotTogglePill,
};
use crate::hooks::use_viewport_engagement::{
    spawn_coalesced_count_flush, use_viewport_engagement_observer,
};
use crate::hooks::{use_paginated_feed, use_stale_guard, FeedPage, Paint};
use crate::platform::timestamp::now_secs;
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::routes::Route;
use crate::stores::fitness_store::{
    self, FITNESS_GOALS, PERSONAL_WORKOUTS, PERSONAL_WORKOUTS_LOADED, PERSONAL_WORKOUTS_LOADING,
};
use crate::stores::social::wot_store;
use crate::stores::ui::settings_store;
use crate::stores::{auth_store, nostr_client};
use crate::utils::nips::nip101e::{self, ExerciseType, KIND_WORKOUT};
use dioxus::prelude::*;
use nostr_sdk::prelude::{Event, EventId, Filter, Kind, PublicKey, Timestamp};
use nostrblue_protocol::fitness_insights::FitnessInsights;
use std::time::Duration;

const PAGE_SIZE: usize = 50;
/// Global workout feed lookback window (14 days).
const GLOBAL_LOOKBACK_SECS: u64 = 14 * 24 * 60 * 60;

/// Primary top-level workout tab.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum WorkoutsTab {
    MyFitness,
    Feed,
}

/// Community feed scope.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FeedScope {
    Following,
    Global,
}

impl FeedScope {
    fn label(self) -> &'static str {
        match self {
            Self::Following => "Following",
            Self::Global => "Global",
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
struct WorkoutsQueryKey {
    scope: FeedScope,
    refresh_nonce: u64,
}

const FEED_ACTIVITY_FILTERS: [ExerciseType; 8] = [
    ExerciseType::Running,
    ExerciseType::Cycling,
    ExerciseType::Strength,
    ExerciseType::Walking,
    ExerciseType::Hiking,
    ExerciseType::Swimming,
    ExerciseType::Yoga,
    ExerciseType::Rowing,
];

fn workouts_page(events: Vec<Event>) -> FeedPage<Event> {
    FeedPage::sized(
        events,
        |ev: &Event| ev.created_at.as_secs().saturating_sub(1),
        PAGE_SIZE,
    )
}

#[component]
pub fn WorkoutsHome() -> Element {
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let initial_signed_in = *nostr_client::HAS_SIGNER.peek()
        || auth_store::AUTH_STATE.peek().is_authenticated;

    let mut active_tab = use_signal(move || {
        if initial_signed_in {
            WorkoutsTab::MyFitness
        } else {
            WorkoutsTab::Feed
        }
    });
    let mut feed_scope = use_signal(move || {
        if initial_signed_in {
            FeedScope::Following
        } else {
            FeedScope::Global
        }
    });
    let mut selected_activity = use_signal(|| None::<ExerciseType>);
    let mut wot_only = use_signal(|| false);
    let mut show_goals_modal = use_signal(|| false);
    let mut personal_error = use_signal(|| None::<String>);
    let refresh_nonce = use_stale_guard();

    // Hydrate 26-week personal workout history once client + signer + NIP-65 relays are ready.
    use_effect(move || {
        let client_ready = *nostr_client::CLIENT_INITIALIZED.read();
        let signer_ready = *nostr_client::HAS_SIGNER.read();
        let relays_ready = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        let loaded = *PERSONAL_WORKOUTS_LOADED.read();
        if client_ready && signer_ready && relays_ready && !loaded {
            spawn(async move {
                if let Err(err) = fitness_store::fetch_personal_workout_history(false).await {
                    personal_error.set(Some(err));
                }
            });
        }
    });

    // Viewport engagement observer for feed cards (replaces leaked per-page subscription handles).
    let pending_counts: Signal<Vec<EventId>> = use_signal(Vec::new);
    let flush_nonce = use_stale_guard();
    let container_id = use_hook(|| format!("workouts-feed-{}", uuid::Uuid::new_v4()));
    let _observer =
        use_viewport_engagement_observer(Some(container_id.clone()), pending_counts, flush_nonce);
    let flush_track = flush_nonce.track();
    use_effect(use_reactive(&flush_track, move |nonce| {
        spawn_coalesced_count_flush(nonce, flush_nonce, pending_counts, 20);
    }));

    let query_key = WorkoutsQueryKey {
        scope: *feed_scope.read(),
        refresh_nonce: refresh_nonce.track(),
    };
    let feed = use_paginated_feed(
        query_key,
        || {
            *nostr_client::CLIENT_INITIALIZED.read()
                && (!*nostr_client::HAS_SIGNER.read()
                    || *crate::stores::relay::USER_RELAYS_APPLIED.read())
        },
        move |key: WorkoutsQueryKey, until: Option<u64>, _paint: Paint<Event>| async move {
            let events = match key.scope {
                FeedScope::Following => load_following_workouts(until).await?,
                FeedScope::Global => load_global_workouts(until).await?,
            };
            Ok(workouts_page(events))
        },
        |ev: &Event| ev.id,
    );

    let units_pref = units::effective_units();
    let current_tab = *active_tab.read();
    let current_scope = *feed_scope.read();

    // Build personal insights reactively whenever workouts or goals change.
    let insights = use_memo(move || {
        let entries = PERSONAL_WORKOUTS.read();
        let goals = FITNESS_GOALS.read();
        FitnessInsights::build(
            &entries,
            &goals,
            now_secs(),
            fitness_store::local_tz_offset_secs(),
        )
    });

    let _wot_ver = *wot_store::WOT_VERSION.read();
    let wot_active = wot_store::is_wot_active();
    let apply_wot_filter =
        current_scope == FeedScope::Global && *wot_only.read() && wot_active;
    let cur_activity = *selected_activity.read();

    let visible_feed_events: Vec<Event> = {
        let my_pk = auth_store::get_pubkey();
        let all = feed.items.read();
        all.iter()
            .filter(|ev| {
                if !apply_wot_filter {
                    return true;
                }
                let pk_hex = ev.pubkey.to_hex();
                my_pk
                    .as_deref()
                    .is_some_and(|me| me.eq_ignore_ascii_case(&pk_hex))
                    || wot_store::is_known_or_trusted(&pk_hex)
            })
            .filter(|ev| {
                let Some(wanted) = cur_activity else {
                    return true;
                };
                nip101e::parse_workout(ev)
                    .ok()
                    .and_then(|w| w.activity_type())
                    == Some(wanted)
            })
            .cloned()
            .collect()
    };

    let client_ready = *nostr_client::CLIENT_INITIALIZED.read()
        && (!has_signer || *crate::stores::relay::USER_RELAYS_APPLIED.read());

    let handle_refresh = move |_| {
        if *active_tab.peek() == WorkoutsTab::MyFitness {
            personal_error.set(None);
            spawn(async move {
                if let Err(err) = fitness_store::fetch_personal_workout_history(true).await {
                    personal_error.set(Some(err));
                }
            });
        } else {
            refresh_nonce.bump();
        }
    };

    rsx! {
        div { class: "min-h-screen bg-background",
            // Unified 52px frosted sticky header (custom mobile header, no redundant page + CTA)
            header { class: "sticky top-0 z-20 bg-background/80 backdrop-blur-md border-b border-border pt-safe-top lg:pt-0",
                div { class: "h-[52px] px-4 flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2.5 min-w-0",
                        MobileMenuAvatarTrigger {}
                        h1 { class: "text-base sm:text-lg font-bold tracking-tight text-foreground truncate",
                            "Workouts"
                        }
                        // Primary segmented switcher: My Fitness | Feed
                        div { class: "inline-flex items-center p-0.5 rounded-full bg-muted/70 border border-border/60 text-xs shrink-0",
                            button {
                                r#type: "button",
                                class: if current_tab == WorkoutsTab::MyFitness {
                                    "px-2.5 sm:px-3 py-1 rounded-full bg-background text-foreground font-semibold shadow-2xs transition cursor-pointer"
                                } else {
                                    "px-2.5 sm:px-3 py-1 rounded-full text-muted-foreground hover:text-foreground transition cursor-pointer"
                                },
                                onclick: move |_| active_tab.set(WorkoutsTab::MyFitness),
                                "My Fitness"
                            }
                            button {
                                r#type: "button",
                                class: if current_tab == WorkoutsTab::Feed {
                                    "px-2.5 sm:px-3 py-1 rounded-full bg-background text-foreground font-semibold shadow-2xs transition cursor-pointer"
                                } else {
                                    "px-2.5 sm:px-3 py-1 rounded-full text-muted-foreground hover:text-foreground transition cursor-pointer"
                                },
                                onclick: move |_| active_tab.set(WorkoutsTab::Feed),
                                "Feed"
                            }
                        }
                    }

                    // Right controls: km/mi unit toggle + Refresh
                    div { class: "flex items-center gap-1.5 shrink-0",
                        div {
                            class: "inline-flex items-center p-0.5 rounded-full bg-muted/70 border border-border/60 text-[11px]",
                            role: "group",
                            aria_label: "Distance units",
                            button {
                                r#type: "button",
                                class: if units_pref == WorkoutUnits::Metric {
                                    "px-2 py-0.5 rounded-full bg-background text-foreground font-semibold shadow-2xs transition cursor-pointer"
                                } else {
                                    "px-2 py-0.5 rounded-full text-muted-foreground hover:text-foreground transition cursor-pointer"
                                },
                                onclick: move |_| {
                                    spawn(async {
                                        settings_store::update_workout_units("metric".to_string()).await;
                                    });
                                },
                                "km"
                            }
                            button {
                                r#type: "button",
                                class: if units_pref == WorkoutUnits::Imperial {
                                    "px-2 py-0.5 rounded-full bg-background text-foreground font-semibold shadow-2xs transition cursor-pointer"
                                } else {
                                    "px-2 py-0.5 rounded-full text-muted-foreground hover:text-foreground transition cursor-pointer"
                                },
                                onclick: move |_| {
                                    spawn(async {
                                        settings_store::update_workout_units("imperial".to_string()).await;
                                    });
                                },
                                "mi"
                            }
                        }
                        button {
                            r#type: "button",
                            class: "p-2 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                            title: "Refresh",
                            aria_label: "Refresh workouts",
                            onclick: handle_refresh,
                            RefreshIcon { class: "w-4 h-4".to_string() }
                        }
                    }
                }

                // Feed sub-bar: Following | Global + WotTogglePill + activity filter pills
                if current_tab == WorkoutsTab::Feed {
                    div { class: "px-4 pb-2.5 pt-0.5 flex flex-wrap items-center gap-2 border-t border-border/40",
                        div { class: "inline-flex items-center p-0.5 rounded-full bg-muted/70 border border-border/60 text-xs shrink-0",
                            for scope_opt in [FeedScope::Following, FeedScope::Global] {
                                {
                                    let is_selected = current_scope == scope_opt;
                                    rsx! {
                                        button {
                                            key: "scope-{scope_opt.label()}",
                                            r#type: "button",
                                            class: if is_selected {
                                                "px-2.5 py-0.5 rounded-full bg-background text-foreground font-semibold shadow-2xs transition cursor-pointer"
                                            } else {
                                                "px-2.5 py-0.5 rounded-full text-muted-foreground hover:text-foreground transition cursor-pointer"
                                            },
                                            onclick: move |_| {
                                                if *feed_scope.peek() != scope_opt {
                                                    feed_scope.set(scope_opt);
                                                }
                                            },
                                            "{scope_opt.label()}"
                                        }
                                    }
                                }
                            }
                        }

                        if current_scope == FeedScope::Global {
                            WotTogglePill {
                                active: *wot_only.read(),
                                compact: true,
                                on_toggle: move |_| {
                                    let next = !*wot_only.peek();
                                    wot_only.set(next);
                                },
                            }
                        }

                        div { class: "flex items-center gap-1.5 overflow-x-auto no-scrollbar py-0.5 flex-1 min-w-0",
                            button {
                                r#type: "button",
                                class: if cur_activity.is_none() {
                                    "px-2.5 py-1 rounded-full text-xs font-semibold bg-foreground text-background shrink-0 transition cursor-pointer"
                                } else {
                                    "px-2.5 py-1 rounded-full text-xs font-medium bg-muted/60 text-muted-foreground hover:text-foreground shrink-0 transition cursor-pointer"
                                },
                                onclick: move |_| selected_activity.set(None),
                                "All"
                            }
                            for ex in FEED_ACTIVITY_FILTERS {
                                {
                                    let active = cur_activity == Some(ex);
                                    rsx! {
                                        button {
                                            key: "act-{ex.code()}",
                                            r#type: "button",
                                            class: if active {
                                                "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-xs font-semibold bg-foreground text-background shrink-0 transition cursor-pointer"
                                            } else {
                                                "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-xs font-medium bg-muted/60 text-muted-foreground hover:text-foreground shrink-0 transition cursor-pointer"
                                            },
                                            onclick: move |_| {
                                                if *selected_activity.peek() == Some(ex) {
                                                    selected_activity.set(None);
                                                } else {
                                                    selected_activity.set(Some(ex));
                                                }
                                            },
                                            ExerciseTypeIcon {
                                                exercise_type: Some(ex),
                                                class: "w-3.5 h-3.5".to_string(),
                                            }
                                            span { "{ex.hashtag()}" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if !client_ready {
                div { class: "max-w-2xl mx-auto",
                    ClientInitializing {}
                }
            } else if current_tab == WorkoutsTab::MyFitness {
                // ── My Fitness Personal Dashboard ─────────────────────────────
                if !has_signer {
                    div { class: "max-w-lg mx-auto px-4 py-14 text-center space-y-4",
                        div { class: "w-14 h-14 mx-auto rounded-2xl bg-primary/10 text-primary flex items-center justify-center",
                            HeartPulseIcon { class: "w-7 h-7".to_string() }
                        }
                        h2 { class: "text-lg font-bold text-foreground",
                            "Your Private Fitness Dashboard"
                        }
                        p { class: "text-sm text-muted-foreground leading-relaxed",
                            "Sign in to track your weekly movement goals, 12-week trends, consistency streaks, and personal records from your NIP-101e workout logs."
                        }
                        div { class: "flex flex-wrap items-center justify-center gap-2 pt-2",
                            button {
                                r#type: "button",
                                class: "px-4 py-2 rounded-xl bg-primary text-primary-foreground text-sm font-medium hover:bg-primary/90 transition cursor-pointer",
                                onclick: move |_| active_tab.set(WorkoutsTab::Feed),
                                "Explore Community Feed"
                            }
                        }
                    }
                } else {
                    div { class: "max-w-5xl mx-auto px-4 py-5 space-y-5",
                        if let Some(err) = personal_error.read().as_ref() {
                            div { class: "p-3.5 rounded-xl bg-destructive/10 border border-destructive/25 text-xs text-destructive flex items-center justify-between gap-2",
                                span { "Failed to load personal workout history: {err}" }
                                button {
                                    r#type: "button",
                                    class: "px-2.5 py-1 rounded-lg bg-destructive text-destructive-foreground font-medium shrink-0 cursor-pointer",
                                    onclick: move |_| {
                                        personal_error.set(None);
                                        spawn(async move {
                                            if let Err(e) = fitness_store::fetch_personal_workout_history(true).await {
                                                personal_error.set(Some(e));
                                            }
                                        });
                                    },
                                    "Retry"
                                }
                            }
                        }

                        if !*PERSONAL_WORKOUTS_LOADED.read() && *PERSONAL_WORKOUTS_LOADING.read() {
                            div { class: "space-y-4 animate-pulse",
                                div { class: "h-44 rounded-2xl bg-muted/50 border border-border/50" }
                                div { class: "grid grid-cols-1 lg:grid-cols-12 gap-5",
                                    div { class: "lg:col-span-7 space-y-4",
                                        div { class: "h-56 rounded-2xl bg-muted/50 border border-border/50" }
                                        div { class: "h-44 rounded-2xl bg-muted/50 border border-border/50" }
                                    }
                                    div { class: "lg:col-span-5 space-y-4",
                                        div { class: "h-48 rounded-2xl bg-muted/50 border border-border/50" }
                                        div { class: "h-56 rounded-2xl bg-muted/50 border border-border/50" }
                                    }
                                }
                            }
                        } else {
                            {
                                let snap = insights.read().clone();
                                let entries_snap = PERSONAL_WORKOUTS.read().clone();
                                rsx! {
                                    // Hero: Weekly Goal Rings + Streak Pill
                                    GoalRingsCard {
                                        insights: snap.clone(),
                                        units_pref,
                                        on_edit_goals: move |_| show_goals_modal.set(true),
                                    }

                                    if entries_snap.is_empty() {
                                        div { class: "p-6 rounded-2xl bg-card border border-border/60 text-center space-y-3",
                                            div { class: "w-11 h-11 mx-auto rounded-xl bg-primary/10 text-primary flex items-center justify-center",
                                                FlameIcon { class: "w-5 h-5".to_string() }
                                            }
                                            h3 { class: "text-sm font-bold text-foreground",
                                                "No workouts logged in the last 26 weeks"
                                            }
                                            p { class: "text-xs text-muted-foreground max-w-md mx-auto",
                                                "Log your first workout to populate your weekly rings, trend bars, consistency heatmap, and personal records."
                                            }
                                            Link {
                                                to: Route::WorkoutNew {},
                                                class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-xl bg-blue-500 hover:bg-blue-600 text-white text-xs font-semibold transition",
                                                "Log Your First Workout"
                                            }
                                        }
                                    }

                                    // 2-column responsive insights grid
                                    div { class: "grid grid-cols-1 lg:grid-cols-12 gap-5",
                                        div { class: "lg:col-span-7 space-y-5",
                                            WeeklyTrendChart { insights: snap.clone() }
                                            ConsistencyHeatmap { insights: snap.clone() }
                                            TrainingPatternsCard { insights: snap.clone() }
                                        }
                                        div { class: "lg:col-span-5 space-y-5",
                                            ActivityMixCard { mix: snap.activity_mix_4w.clone() }
                                            PersonalRecordsCard {
                                                records: snap.personal_records.clone(),
                                                units_pref,
                                            }
                                            RecentTrainingLog {
                                                entries: entries_snap,
                                                units_pref,
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            } else {
                // ── Community Workouts Feed ───────────────────────────────────
                div { id: "{container_id}", class: "max-w-2xl mx-auto",
                    if let Some(err) = feed.error.read().as_ref() {
                        div { class: "text-center py-12 px-4 space-y-3",
                            div { class: "w-12 h-12 mx-auto rounded-2xl bg-destructive/10 text-destructive flex items-center justify-center",
                                HeartPulseIcon { class: "w-6 h-6".to_string() }
                            }
                            h3 { class: "text-base font-semibold text-foreground", "Couldn't load workouts" }
                            p { class: "text-sm text-muted-foreground max-w-md mx-auto", "{err}" }
                            button {
                                r#type: "button",
                                class: "px-5 py-2 rounded-xl bg-primary text-primary-foreground text-sm font-medium hover:bg-primary/90 transition cursor-pointer",
                                onclick: move |_| {
                                    refresh_nonce.bump();
                                },
                                "Try Again"
                            }
                        }
                    } else if *feed.loading.read() && visible_feed_events.is_empty() {
                        div { class: "divide-y divide-border",
                            for idx in 0..4 {
                                div {
                                    key: "wk-skel-{idx}",
                                    class: "p-4 space-y-3 animate-pulse",
                                    div { class: "flex items-center gap-3",
                                        div { class: "w-10 h-10 rounded-full bg-muted" }
                                        div { class: "space-y-1.5 flex-1",
                                            div { class: "h-3.5 w-32 rounded bg-muted" }
                                            div { class: "h-3 w-20 rounded bg-muted" }
                                        }
                                    }
                                    div { class: "h-24 rounded-xl bg-muted/60" }
                                }
                            }
                        }
                    } else if visible_feed_events.is_empty() {
                        div { class: "text-center py-14 px-4 space-y-3",
                            div { class: "w-12 h-12 mx-auto rounded-2xl bg-muted text-muted-foreground flex items-center justify-center",
                                DumbbellIcon { class: "w-6 h-6".to_string() }
                            }
                            h3 { class: "text-base font-semibold text-foreground", "No matching workouts" }
                            p { class: "text-sm text-muted-foreground max-w-sm mx-auto",
                                if cur_activity.is_some() || apply_wot_filter {
                                    "Try clearing your activity or Web-of-Trust filter to see more workouts."
                                } else if current_scope == FeedScope::Following {
                                    "Workouts from people you follow will appear here."
                                } else {
                                    "Recent workouts from across Nostr will appear here."
                                }
                            }
                            div { class: "flex items-center justify-center gap-2 pt-1",
                                if cur_activity.is_some() || apply_wot_filter {
                                    button {
                                        r#type: "button",
                                        class: "px-4 py-2 rounded-xl border border-border text-sm font-medium hover:bg-accent transition cursor-pointer",
                                        onclick: move |_| {
                                            selected_activity.set(None);
                                            wot_only.set(false);
                                        },
                                        "Reset Filters"
                                    }
                                }
                                Link {
                                    to: Route::WorkoutNew {},
                                    class: "px-4 py-2 rounded-xl bg-blue-500 hover:bg-blue-600 text-white text-sm font-medium transition",
                                    "Log a Workout"
                                }
                            }
                        }
                    } else {
                        div { class: "divide-y divide-border",
                            for event in visible_feed_events {
                                WorkoutCard {
                                    key: "{event.id}",
                                    event,
                                    show_wot_cue: current_scope == FeedScope::Global,
                                }
                            }
                        }
                        div { id: "{feed.sentinel_id}", class: "p-8 flex justify-center",
                            if *feed.loading_more.read() {
                                div { class: "flex items-center gap-3 text-sm text-muted-foreground",
                                    span { class: "inline-block w-4 h-4 border-2 border-current border-t-transparent rounded-full animate-spin" }
                                    "Loading more..."
                                }
                            } else if feed.load_more_error.read().is_some() {
                                LoadMoreNotice {
                                    on_retry: move |_| feed.retry_load_more.call(()),
                                }
                            } else if !*feed.has_more.read() {
                                p { class: "text-muted-foreground text-xs", "You're all caught up" }
                            }
                        }
                    }
                }
            }

            if *show_goals_modal.read() {
                FitnessGoalsModal {
                    initial: FITNESS_GOALS.read().clone(),
                    units_pref,
                    on_close: move |_| show_goals_modal.set(false),
                }
            }
        }
    }
}

/// Load workouts from followed users (NIP-101e `kind:1301`).
async fn load_following_workouts(until: Option<u64>) -> Result<Vec<Event>, String> {
    let pubkey_str = auth_store::get_pubkey()
        .ok_or("Sign in to view workouts from people you follow.")?;
    let contacts = nostr_client::fetch_contacts(pubkey_str).await?;
    let authors: Vec<PublicKey> = contacts
        .iter()
        .filter_map(|c| PublicKey::parse(c).ok())
        .collect();
    if authors.is_empty() {
        return Ok(Vec::new());
    }
    let mut filter = Filter::new()
        .kind(Kind::from(KIND_WORKOUT))
        .authors(authors)
        .limit(PAGE_SIZE);
    if let Some(until_ts) = until {
        filter = filter.until(Timestamp::from(until_ts));
    }
    let events = nostr_client::fetch_events_db_merge(filter, Duration::from_secs(10))
        .await
        .map_err(|e| format!("Failed to fetch workouts: {e}"))?;
    let mut event_vec: Vec<Event> = events.into_iter().collect();
    event_vec.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
    Ok(event_vec)
}

/// Load recent community workouts (NIP-101e `kind:1301`, 14-day lookback).
async fn load_global_workouts(until: Option<u64>) -> Result<Vec<Event>, String> {
    let mut filter = Filter::new()
        .kind(Kind::from(KIND_WORKOUT))
        .limit(PAGE_SIZE)
        .since(Timestamp::from(
            now_secs().saturating_sub(GLOBAL_LOOKBACK_SECS),
        ));
    if let Some(until_ts) = until {
        filter = filter.until(Timestamp::from(until_ts));
    }
    let events = nostr_client::fetch_events_db_merge(filter, Duration::from_secs(10))
        .await
        .map_err(|e| format!("Failed to fetch workouts: {e}"))?;
    let mut event_vec: Vec<Event> = events.into_iter().collect();
    event_vec.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
    Ok(event_vec)
}
