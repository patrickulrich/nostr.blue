//! Workout card renderer for NIP-101e `kind:1301` events.
//!
//! Renders both activity-form cardio metrics and strength-form breakdowns
//! with kind-33401 template resolution, `AuthorHeader`, `WotAuthorCue`,
//! `NoteFollowReportBanner`, `PinSaveButton`, `ShareModal`, and `ActionMenu`.

use super::exercise_type_icon::ExerciseTypeIcon;
use super::units::{self, WorkoutUnits};
use crate::components::icons::{
    BookmarkIcon, FlagIcon, MessageCircleIcon, Repeat2Icon, ShareIcon, ZapIcon,
};
use crate::components::{
    ActionMenuPanel, ActionMenuTrigger, AuthorHeader, ConfirmModal, NoteFollowReportBanner,
    PinSaveButton, ReactionButton, ReplyComposer, ReportModal, RichContent, SensitiveContent,
    ShareModal, ShareTarget, WotAuthorCue, ZapModal,
};
use crate::hooks::{get_global_interaction, use_reaction};
use crate::routes::Route;
use crate::services::aggregation::InteractionCounts;
use crate::stores::bookmarks;
use crate::stores::nostr_client::{delete_repost, publish_repost, HAS_SIGNER};
use crate::stores::pin_boards_store::{PinContentType, PinReference};
use crate::stores::workout_template_cache;
use crate::utils::format::format_relative_time_or;
use crate::utils::nip36;
use crate::utils::nips::nip101e::{
    self, format_duration_time, ExerciseGroup, ExerciseSet, ExerciseType, WorkoutRecord,
};
use crate::utils::nips::nip19_urls::note_route_id;
use crate::utils::{is_valid_http_url, truncate_pubkey};
use dioxus::prelude::*;
#[cfg(feature = "web")]
use dioxus::web::WebEventExt;
use nostr::nips::nip19::Nip19Event;
use nostr_sdk::prelude::{Event as NostrEvent, ToBech32};

#[derive(Clone, Copy, PartialEq)]
enum HeroKind {
    Distance,
    Steps,
    Duration,
    None,
}

fn type_label(workout: &WorkoutRecord) -> String {
    if let Some(t) = workout.activity_type() {
        return t.hashtag().to_string();
    }
    if let Some(verb) = &workout.exercise {
        let mut chars = verb.chars();
        return match chars.next() {
            Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
            None => "Workout".to_string(),
        };
    }
    if let Some(code) = &workout.workout_type_code {
        let mut chars = code.chars();
        return match chars.next() {
            Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
            None => "Workout".to_string(),
        };
    }
    "Workout".to_string()
}

fn format_set(set: &ExerciseSet, u: WorkoutUnits) -> String {
    match (set.reps, set.weight_kg) {
        (Some(reps), Some(_)) => {
            let w = set
                .weight_kg
                .map(|kg| units::format_weight_kg(kg, u))
                .unwrap_or_default();
            format!("{reps} \u{d7} {w}")
        }
        (Some(reps), None) => format!("{reps} reps"),
        (None, Some(_)) => set
            .weight_kg
            .map(|kg| units::format_weight_kg(kg, u))
            .unwrap_or_default(),
        (None, None) => "\u{2014}".to_string(),
    }
}

fn summary_line(group: &ExerciseGroup, u: WorkoutUnits) -> String {
    let descriptors: Vec<String> = group.sets.iter().map(|s| format_set(s, u)).collect();
    if descriptors.len() > 1 && descriptors.windows(2).all(|w| w[0] == w[1]) {
        format!("{} \u{d7} {}", descriptors.len(), descriptors[0])
    } else {
        descriptors.join(", ")
    }
}

fn hero_kind(workout: &WorkoutRecord) -> HeroKind {
    if let Some(d) = &workout.distance
        && d.to_meters() > 0.0
    {
        return HeroKind::Distance;
    }
    if workout.steps.is_some() {
        return HeroKind::Steps;
    }
    if workout.effective_duration_seconds().is_some() {
        return HeroKind::Duration;
    }
    HeroKind::None
}

fn build_stats(workout: &WorkoutRecord, hero: HeroKind, u: WorkoutUnits) -> Vec<(String, String)> {
    let mut stats: Vec<(String, String)> = Vec::new();
    let groups = workout.exercise_groups();
    if !groups.is_empty() {
        stats.push((groups.len().to_string(), "Exercises".to_string()));
        let set_count: usize = groups.iter().map(|g| g.sets.len()).sum();
        stats.push((set_count.to_string(), "Sets".to_string()));
        if groups.iter().any(|g| g.total_volume_kg().is_some()) {
            let total_volume: f64 = groups.iter().filter_map(|g| g.total_volume_kg()).sum();
            stats.push((units::format_weight_kg(total_volume, u), "Volume".to_string()));
        }
    }
    let duration = workout.effective_duration_seconds();
    let distance = workout.distance.as_ref();
    if hero != HeroKind::Duration
        && let Some(d) = duration
    {
        stats.push((format_duration_time(d), "Duration".to_string()));
    }
    if hero != HeroKind::Distance
        && let Some(d) = distance
    {
        let (value, unit) = units::format_distance_parts(d.to_meters(), u);
        stats.push((format!("{value} {unit}"), "Distance".to_string()));
    }
    if let (Some(d), Some(dist)) = (duration, distance)
        && dist.to_meters() > 0.0
    {
        let label = if workout.activity_type() == Some(ExerciseType::Cycling) {
            units::speed_label(d, dist.to_meters(), u)
        } else {
            units::pace_label(d, dist.to_meters(), u)
        };
        if !label.is_empty() {
            let name = if workout.activity_type() == Some(ExerciseType::Cycling) {
                "Speed"
            } else {
                "Pace"
            };
            stats.push((label, name.to_string()));
        }
    }
    if let Some(gain) = &workout.elevation_gain {
        stats.push((
            units::format_elevation(gain.to_meters(), u),
            "Elevation gain".to_string(),
        ));
    }
    if let Some(loss) = &workout.elevation_loss {
        stats.push((
            units::format_elevation(loss.to_meters(), u),
            "Elevation loss".to_string(),
        ));
    }
    if let Some(kcal) = workout.calories {
        stats.push((format!("{kcal} kcal"), "Calories".to_string()));
    }
    if hero != HeroKind::Steps
        && let Some(steps) = workout.steps
    {
        stats.push((steps.to_string(), "Steps".to_string()));
    }
    if let Some(bpm) = workout.avg_heart_rate {
        stats.push((format!("{bpm} bpm"), "Heart rate".to_string()));
    }
    if let Some(bpm) = workout.max_heart_rate {
        stats.push((format!("{bpm} bpm"), "Max heart rate".to_string()));
    }
    if let Some(sets) = workout.sets {
        stats.push((sets.to_string(), "Sets".to_string()));
    }
    if let Some(reps) = workout.reps {
        stats.push((reps.to_string(), "Reps".to_string()));
    }
    if let Some(w) = &workout.weight {
        stats.push((
            units::format_weight_kg(w.to_kilograms(), u),
            "Weight".to_string(),
        ));
    }
    stats
}

#[component]
fn ExerciseRow(group: ExerciseGroup, units_pref: WorkoutUnits) -> Element {
    let reference = group.reference.clone();
    use_effect(use_reactive(&reference, |r: String| {
        spawn(async move {
            workout_template_cache::fetch_template(r).await;
        });
    }));
    let _version = *workout_template_cache::WORKOUT_TEMPLATE_CACHE_VERSION.read();
    let fallback = group.display_name().unwrap_or_else(|| "\u{2014}".to_string());
    let name = workout_template_cache::cached_title(&group.reference).unwrap_or(fallback);
    let summary = summary_line(&group, units_pref);
    rsx! {
        div { class: "flex w-full items-start justify-between gap-2",
            span { class: "text-sm font-medium flex-1 break-words", "{name}" }
            span { class: "text-xs text-muted-foreground whitespace-nowrap tabular-nums", "{summary}" }
        }
    }
}

#[component]
pub fn WorkoutCard(
    event: NostrEvent,
    #[props(default = None)] precomputed_counts: Option<InteractionCounts>,
    #[props(default = None)] replies_count: Option<usize>,
    #[props(default = None)] on_comment_created: Option<EventHandler<NostrEvent>>,
    #[props(default = true)] show_wot_cue: bool,
    #[props(default = true)] show_report_banner: bool,
) -> Element {
    let visibility = crate::stores::social::content_policy::use_event_visibility(event.clone());
    let parsed_workout = nip101e::parse_workout(&event).ok();

    let author_pubkey = event.pubkey.to_hex();
    let event_id = event.id;
    let event_id_hex = event_id.to_hex();
    let created_at = event.created_at;
    let author_metadata = crate::hooks::use_author_metadata(if parsed_workout.is_some() {
        author_pubkey.clone()
    } else {
        String::new()
    });
    let nav = use_navigator();

    let mut is_reposting = use_signal(|| false);
    let mut is_reposted = use_signal(|| false);
    let mut user_repost_id = use_signal(|| None::<String>);
    let mut show_repost_menu = use_signal(|| false);
    let mut show_undo_repost_confirm = use_signal(|| false);
    let mut is_zapped = use_signal(|| false);
    let mut show_zap_modal = use_signal(|| false);
    let mut show_comment_composer = use_signal(|| false);
    let mut show_share_modal = use_signal(|| false);
    let mut show_action_menu = use_signal(|| false);
    let mut show_report_modal = use_signal(|| false);
    let mut is_bookmarking = use_signal(|| false);

    let is_bookmarked = bookmarks::is_bookmarked(&event_id_hex);
    let has_signer = *HAS_SIGNER.read();

    let mut reply_count = use_signal(|| 0usize);
    let mut repost_count = use_signal(|| 0usize);
    let mut zap_amount_sats = use_signal(|| 0u64);

    // Subscribe to viewport-batched global interaction counts if precomputed_counts is None
    let effective_counts = precomputed_counts
        .clone()
        .or_else(|| get_global_interaction(&event_id_hex));

    let reaction = use_reaction(
        event_id_hex.clone(),
        author_pubkey.clone(),
        effective_counts.as_ref(),
    );

    use_effect(use_reactive(&effective_counts, move |counts_opt| {
        if let Some(counts) = counts_opt {
            reply_count.set(counts.replies.min(501));
            repost_count.set(counts.reposts.min(501));
            zap_amount_sats.set(counts.zap_amount_sats);
            is_reposted.set(counts.user_reposted.unwrap_or(false));
            user_repost_id.set(counts.user_repost_id.clone());
            is_zapped.set(counts.user_zapped.unwrap_or(false));
        }
    }));

    let Some(workout) = parsed_workout else {
        return rsx! {};
    };

    let units_pref = units::effective_units();
    let hero = hero_kind(&workout);
    let stats = build_stats(&workout, hero, units_pref);
    let exercise_groups = workout.exercise_groups();
    let label = type_label(&workout);

    let author_name = author_metadata
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&author_pubkey));
    let author_pic = author_metadata
        .read()
        .as_ref()
        .and_then(|m| m.picture.clone())
        .filter(|u| is_valid_http_url(u));
    let time_ago = format_relative_time_or(created_at.as_secs(), "now");
    let content_warning = nip36::get_content_warning(&event.tags);

    let repost_button_class = if *is_reposted.read() {
        "flex items-center text-green-500 transition"
    } else {
        "flex items-center text-muted-foreground hover:text-green-500 transition"
    };
    let zap_button_class = if *is_zapped.read() {
        "flex items-center gap-1 text-amber-500 transition px-2 py-1.5 rounded-lg"
    } else {
        "flex items-center gap-1 text-muted-foreground hover:text-amber-500 hover:bg-amber-500/10 transition px-2 py-1.5 rounded-lg"
    };
    let bookmark_button_class = if is_bookmarked {
        "flex items-center text-blue-500 transition"
    } else {
        "flex items-center text-muted-foreground hover:text-blue-500 transition"
    };

    let event_id_for_nav = event_id_hex.clone();
    let author_for_nav = author_pubkey.clone();
    let event_id_repost = event_id_hex.clone();
    let event_id_bookmark = event_id_hex.clone();
    let source_badge = workout.source_or_client().map(|s| s.to_uppercase());
    let splits_count = workout.splits.len();

    if crate::stores::social::content_policy::is_hidden(&visibility.read()) {
        return rsx! {};
    }

    rsx! {
        article {
            class: "bg-card rounded-2xl border border-border/60 shadow-2xs hover:border-border transition p-4 cursor-pointer",
            "data-card-root": "true",
            "data-event-id": "{event_id_hex}",
            onclick: move |_evt: MouseEvent| {
                #[cfg(feature = "web")]
                {
                    if crate::platform::dom::target_matches(
                        _evt.data.as_web_event().as_ref(),
                        crate::platform::dom::CONTROL_IN_CARD_SELECTOR,
                    ) {
                        return;
                    }
                }
                nav.push(Route::AddressViewer {
                    address: note_route_id(&event_id_for_nav, Some(&author_for_nav)),
                });
            },

            if show_report_banner {
                div { class: "empty:hidden mb-2",
                    NoteFollowReportBanner { event_id: event_id_hex.clone() }
                }
            }

            // AuthorHeader + WoT cue + 3-dot ActionMenu
            div { class: "mb-3",
                AuthorHeader {
                    pubkey: author_pubkey.clone(),
                    name: author_name.clone(),
                    picture: author_pic,
                    avatar_class: "w-8 h-8 rounded-full".to_string(),
                    disc_class: "bg-primary/15 text-primary text-xs font-semibold".to_string(),
                    subtitle: Some(rsx! {
                        div { class: "flex items-center gap-1.5 text-xs text-muted-foreground",
                            span { "{time_ago}" }
                            if show_wot_cue {
                                WotAuthorCue { author_pubkey: author_pubkey.clone() }
                            }
                        }
                    }),
                    div {
                        class: "flex items-center gap-1.5 shrink-0",
                        onclick: move |e: MouseEvent| e.stop_propagation(),
                        if let Some(ref badge) = source_badge {
                            span { class: "text-[10px] font-semibold text-blue-600 dark:text-blue-400 bg-blue-500/12 rounded-full px-2 py-0.5 uppercase tracking-wide shrink-0",
                                "{badge}"
                            }
                        }
                        div { class: "relative",
                            ActionMenuTrigger {
                                label: "Workout options".to_string(),
                                is_open: show_action_menu,
                                class: Some("p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer".to_string()),
                                icon_class: "w-4 h-4".to_string(),
                            }
                            if *show_action_menu.read() {
                                ActionMenuPanel {
                                    label: "Workout options".to_string(),
                                    is_open: show_action_menu,
                                    class: Some("absolute right-0 top-full mt-1 bg-card border border-border rounded-xl shadow-xl py-1 min-w-[160px] z-50".to_string()),
                                    button {
                                        r#type: "button",
                                        class: "w-full px-3 py-2 text-left hover:bg-accent text-xs font-medium flex items-center gap-2 text-foreground cursor-pointer",
                                        onclick: move |e: MouseEvent| {
                                            e.stop_propagation();
                                            show_action_menu.set(false);
                                            show_share_modal.set(true);
                                        },
                                        ShareIcon { class: "w-3.5 h-3.5".to_string(), filled: false }
                                        span { "Share Workout" }
                                    }
                                    if has_signer {
                                        button {
                                            r#type: "button",
                                            class: "w-full px-3 py-2 text-left hover:bg-destructive/10 text-xs font-medium flex items-center gap-2 text-destructive cursor-pointer",
                                            onclick: move |e: MouseEvent| {
                                                e.stop_propagation();
                                                show_action_menu.set(false);
                                                show_report_modal.set(true);
                                            },
                                            FlagIcon { class: "w-3.5 h-3.5".to_string() }
                                            span { "Report (NIP-56)" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            {
                let inner = rsx! {
                    // Workout header: activity icon + title + splits badge
                    div { class: "flex items-center gap-3",
                        div { class: "w-10 h-10 rounded-xl bg-blue-500/12 text-blue-600 dark:text-blue-400 flex items-center justify-center shrink-0",
                            ExerciseTypeIcon {
                                exercise_type: workout.activity_type(),
                                class: "w-5 h-5".to_string(),
                            }
                        }
                        div { class: "flex-1 min-w-0",
                            div { class: "font-semibold text-sm sm:text-base text-foreground truncate",
                                "{workout.title.clone().unwrap_or_else(|| label.clone())}"
                            }
                            div { class: "flex items-center gap-2 text-xs text-muted-foreground",
                                if workout.title.is_some() {
                                    span { class: "truncate", "{label}" }
                                }
                                if splits_count > 0 {
                                    span { class: "px-1.5 py-0.5 rounded-full bg-muted text-[10px] font-medium",
                                        "{splits_count} splits"
                                    }
                                }
                            }
                        }
                    }

                    // Hero metric
                    {
                        match hero {
                            HeroKind::Distance => {
                                let (value, unit) = units::format_distance_parts(
                                    workout.distance.as_ref().unwrap().to_meters(),
                                    units_pref,
                                );
                                rsx! {
                                    div { class: "mt-3",
                                        div { class: "flex items-baseline gap-1",
                                            span { class: "text-3xl font-bold text-foreground tabular-nums", "{value}" }
                                            span { class: "text-sm font-medium text-muted-foreground", "{unit}" }
                                        }
                                        div { class: "text-xs text-muted-foreground", "Distance" }
                                    }
                                }
                            }
                            HeroKind::Steps => {
                                rsx! {
                                    div { class: "mt-3",
                                        span { class: "text-3xl font-bold text-foreground tabular-nums", "{workout.steps.unwrap()}" }
                                        div { class: "text-xs text-muted-foreground", "Steps" }
                                    }
                                }
                            }
                            HeroKind::Duration => {
                                rsx! {
                                    div { class: "mt-3",
                                        span { class: "text-3xl font-bold text-foreground tabular-nums", "{format_duration_time(workout.effective_duration_seconds().unwrap())}" }
                                        div { class: "text-xs text-muted-foreground", "Duration" }
                                    }
                                }
                            }
                            HeroKind::None => rsx! {},
                        }
                    }

                    // Stats grid
                    if !stats.is_empty() {
                        div { class: "grid grid-cols-3 gap-x-3 gap-y-2 mt-3 pt-3 border-t border-border/50",
                            for (i, (value, stat_label)) in stats.iter().enumerate() {
                                div { key: "{i}",
                                    span { class: "block text-sm font-semibold text-foreground tabular-nums", "{value}" }
                                    span { class: "block text-[11px] text-muted-foreground", "{stat_label}" }
                                }
                            }
                        }
                    }

                    // Strength-form exercise breakdown
                    if !exercise_groups.is_empty() {
                        div { class: "mt-3 pt-3 border-t border-border/50 space-y-1.5",
                            for (i, group) in exercise_groups.iter().enumerate() {
                                ExerciseRow { key: "{i}", group: group.clone(), units_pref }
                            }
                        }
                    }

                    // Notes content
                    if !workout.content.trim().is_empty() {
                        div { class: "mt-3 text-sm text-foreground break-words leading-relaxed",
                            RichContent {
                                content: workout.content.clone(),
                                tags: event.tags.iter().cloned().collect(),
                            }
                        }
                    }
                };
                if let Some(reason) = content_warning {
                    rsx! { SensitiveContent { reason, {inner} } }
                } else {
                    inner
                }
            }

            // Interaction bar
            div {
                class: "flex items-center justify-between max-w-md mt-3 pt-2 border-t border-border/50 -ml-2",
                onclick: move |e: MouseEvent| e.stop_propagation(),
                button {
                    r#type: "button",
                    aria_label: "Comment",
                    class: "flex items-center gap-1 hover:text-blue-500 hover:bg-blue-500/10 transition px-2 py-1.5 rounded-lg text-muted-foreground cursor-pointer",
                    onclick: move |e: MouseEvent| {
                        e.stop_propagation();
                        show_comment_composer.set(true);
                    },
                    MessageCircleIcon { class: "h-4 w-4".to_string(), filled: false }
                    span { class: "text-xs tabular-nums",
                        {
                            let count = replies_count.unwrap_or(*reply_count.read());
                            if count > 500 {
                                "500+".to_string()
                            } else if count > 0 {
                                count.to_string()
                            } else {
                                "".to_string()
                            }
                        }
                    }
                }
                div { class: "relative",
                    button {
                        r#type: "button",
                        aria_label: "Repost",
                        class: "{repost_button_class} hover:bg-green-500/10 gap-1 px-2 py-1.5 rounded-lg cursor-pointer",
                        disabled: !has_signer || *is_reposting.read(),
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            if has_signer && !*is_reposting.read() {
                                show_repost_menu.toggle();
                            }
                        },
                        Repeat2Icon { class: "h-4 w-4".to_string(), filled: false }
                        span { class: "text-xs tabular-nums",
                            {
                                let count = *repost_count.read();
                                if count > 500 {
                                    "500+".to_string()
                                } else if count > 0 {
                                    count.to_string()
                                } else {
                                    "".to_string()
                                }
                            }
                        }
                    }
                    if *show_repost_menu.read() {
                        ActionMenuPanel {
                            label: "Repost options".to_string(),
                            is_open: show_repost_menu,
                            class: Some("absolute bottom-full left-0 mb-1 bg-card border border-border rounded-xl shadow-lg py-1 min-w-[130px] z-50".to_string()),
                            button {
                                r#type: "button",
                                class: "w-full px-3 py-2 text-left hover:bg-accent text-xs font-medium flex items-center gap-2 cursor-pointer",
                                onclick: move |e: MouseEvent| {
                                    e.stop_propagation();
                                    show_repost_menu.set(false);
                                    if *is_reposted.read() {
                                        show_undo_repost_confirm.set(true);
                                    } else {
                                        let event_id_clone = event_id_repost.clone();
                                        is_reposting.set(true);
                                        spawn(async move {
                                            match publish_repost(event_id_clone, None).await {
                                                Ok(repost_id) => {
                                                    is_reposted.set(true);
                                                    user_repost_id.set(Some(repost_id));
                                                    let cur = *repost_count.peek();
                                                    repost_count.set((cur + 1).min(501));
                                                }
                                                Err(e) => log::error!("Failed to repost: {e}"),
                                            }
                                            is_reposting.set(false);
                                        });
                                    }
                                },
                                Repeat2Icon { class: "h-3.5 w-3.5".to_string(), filled: false }
                                if *is_reposted.read() { "Undo Repost" } else { "Repost" }
                            }
                            button {
                                r#type: "button",
                                class: "w-full px-3 py-2 text-left hover:bg-accent text-xs font-medium flex items-center gap-2 cursor-pointer",
                                onclick: move |e: MouseEvent| {
                                    e.stop_propagation();
                                    show_repost_menu.set(false);
                                    let nevent = Nip19Event::new(event.id).author(event.pubkey);
                                    if let Ok(nevent_str) = nevent.to_bech32() {
                                        nav.push(Route::NoteNew {
                                            quote: Some(nevent_str),
                                        });
                                    }
                                },
                                crate::components::icons::ChatDotsIcon { class: "h-3.5 w-3.5".to_string() }
                                "Quote"
                            }
                        }
                    }
                }
                ReactionButton { reaction: reaction.clone(), has_signer }
                {
                    let has_lightning = author_metadata
                        .read()
                        .as_ref()
                        .and_then(|m| m.lud16.as_ref().or(m.lud06.as_ref()))
                        .is_some();
                    if has_lightning {
                        rsx! {
                            button {
                                r#type: "button",
                                aria_label: "Zap",
                                class: "{zap_button_class} cursor-pointer",
                                onclick: move |e: MouseEvent| {
                                    e.stop_propagation();
                                    show_zap_modal.set(true);
                                },
                                ZapIcon { class: "h-4 w-4".to_string(), filled: *is_zapped.read() }
                                span { class: "text-xs tabular-nums",
                                    {
                                        let amount = *zap_amount_sats.read();
                                        if amount > 0 {
                                            crate::utils::format::format_sats_compact(amount)
                                        } else {
                                            "".to_string()
                                        }
                                    }
                                }
                            }
                        }
                    } else {
                        rsx! {}
                    }
                }
                button {
                    r#type: "button",
                    aria_label: "Bookmark",
                    class: "{bookmark_button_class} hover:bg-blue-500/10 px-2 py-1.5 rounded-lg cursor-pointer",
                    disabled: !has_signer || *is_bookmarking.read(),
                    onclick: move |e: MouseEvent| {
                        e.stop_propagation();
                        if !has_signer || *is_bookmarking.read() {
                            return;
                        }
                        let event_id_clone = event_id_bookmark.clone();
                        let currently_bookmarked = bookmarks::is_bookmarked(&event_id_clone);
                        is_bookmarking.set(true);
                        spawn(async move {
                            let result = if currently_bookmarked {
                                bookmarks::unbookmark_event(event_id_clone).await
                            } else {
                                bookmarks::bookmark_event(event_id_clone).await
                            };
                            if let Err(e) = result {
                                log::error!("Failed to toggle bookmark: {e}");
                            }
                            is_bookmarking.set(false);
                        });
                    },
                    BookmarkIcon { class: "h-4 w-4".to_string(), filled: is_bookmarked }
                }
                if has_signer {
                    PinSaveButton {
                        reference: PinReference::Event {
                            id: event_id_hex.clone(),
                            relay_hint: None,
                        },
                        content_type: PinContentType::Note,
                        title: workout
                            .title
                            .clone()
                            .unwrap_or_else(|| format!("{label} workout")),
                        icon_only: true,
                    }
                }
                button {
                    r#type: "button",
                    aria_label: "Share",
                    class: "flex items-center text-muted-foreground hover:text-blue-500 hover:bg-blue-500/10 px-2 py-1.5 rounded-lg transition cursor-pointer",
                    onclick: move |e: MouseEvent| {
                        e.stop_propagation();
                        show_share_modal.set(true);
                    },
                    ShareIcon { class: "h-4 w-4".to_string(), filled: false }
                }
            }

            if *show_share_modal.read() {
                ShareModal {
                    target: ShareTarget::event(&event, None),
                    on_close: move |_| show_share_modal.set(false),
                }
            }

            if *show_report_modal.read() {
                ReportModal {
                    event_id: event_id_hex.clone(),
                    author_pubkey: author_pubkey.clone(),
                    on_close: move |_| show_report_modal.set(false),
                }
            }

            if *show_zap_modal.read() {
                {
                    let meta = author_metadata.read();
                    let recipient_name = meta
                        .as_ref()
                        .and_then(crate::stores::profiles::display_name_or_name)
                        .unwrap_or_else(|| truncate_pubkey(&author_pubkey));
                    let lud16 = meta.as_ref().and_then(|m| m.lud16.clone());
                    let lud06 = meta.as_ref().and_then(|m| m.lud06.clone());
                    rsx! {
                        ZapModal {
                            recipient_pubkey: author_pubkey.clone(),
                            recipient_name,
                            lud16,
                            lud06,
                            event_id: Some(event_id_hex.clone()),
                            zap_splits: nostrblue_protocol::zap_splits::parse_zap_splits(event.tags.as_slice()),
                            zapraiser_target_sats: nostrblue_protocol::zap_splits::parse_zapraiser_sats(event.tags.as_slice()),
                            on_close: move |_| show_zap_modal.set(false),
                        }
                    }
                }
            }

            if *show_comment_composer.read() {
                ReplyComposer {
                    target: event.clone(),
                    root_event: None,
                    on_close: move |_| show_comment_composer.set(false),
                    on_success: move |comment_event: NostrEvent| {
                        if on_comment_created.is_none() {
                            let cur = *reply_count.peek();
                            reply_count.set((cur + 1).min(501));
                        }
                        if let Some(handler) = on_comment_created.as_ref() {
                            handler.call(comment_event);
                        }
                        show_comment_composer.set(false);
                    },
                }
            }

            if *show_undo_repost_confirm.read() {
                ConfirmModal {
                    title: "Undo Repost".to_string(),
                    message: "Are you sure you want to undo this repost?".to_string(),
                    confirm_text: Some("Undo".to_string()),
                    cancel_text: None,
                    on_confirm: move |_| {
                        show_undo_repost_confirm.set(false);
                        if let Some(repost_id) = user_repost_id.peek().clone() {
                            is_reposting.set(true);
                            spawn(async move {
                                match delete_repost(repost_id).await {
                                    Ok(_) => {
                                        is_reposted.set(false);
                                        user_repost_id.set(None);
                                        let cur = *repost_count.peek();
                                        if cur > 0 {
                                            repost_count.set(cur - 1);
                                        }
                                    }
                                    Err(e) => log::error!("Failed to undo repost: {e}"),
                                }
                                is_reposting.set(false);
                            });
                        }
                    },
                    on_cancel: move |_| show_undo_repost_confirm.set(false),
                }
            }
        }
    }
}
