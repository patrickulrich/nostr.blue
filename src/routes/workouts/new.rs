//! Workout composer (NIP-101e · Kind 1301).
//!
//! Modernized on `ComposerShell` while preserving the AOSP Health Connect
//! workout-prefill carousel on Android.

use crate::components::toast::show_queued_toast;
use crate::components::workout::units;
use crate::components::{
    ComposerCard, ComposerField, ComposerSegmentedControl, ComposerShell, ComposerWidth,
    ExerciseTypeIcon, SegmentedOption,
};
use crate::hooks::{calculate_multi_hash, use_unsaved_changes};
use crate::routes::Route;
use crate::stores::create_menu_store::CreateAction;
use crate::stores::nostr_client::{self, HAS_SIGNER};
use crate::utils::nips::nip101e::ExerciseType;
use dioxus::prelude::*;
use nostrblue_ui::toast::consume_toast;

fn duration_seconds(h: &str, m: &str, s: &str) -> u64 {
    h.trim()
        .parse::<u64>()
        .unwrap_or(0)
        .saturating_mul(3600)
        .saturating_add(m.trim().parse::<u64>().unwrap_or(0).saturating_mul(60))
        .saturating_add(s.trim().parse::<u64>().unwrap_or(0))
}

#[component]
pub fn WorkoutNew() -> Element {
    let navigator = navigator();
    let toast = consume_toast();
    let mut exercise = use_signal(|| ExerciseType::Running);
    let mut title = use_signal(String::new);
    let mut hours = use_signal(String::new);
    let mut minutes = use_signal(String::new);
    let mut seconds = use_signal(String::new);
    let mut distance = use_signal(String::new);
    let mut distance_unit = use_signal(|| match units::effective_units() {
        units::WorkoutUnits::Imperial => "mi".to_string(),
        units::WorkoutUnits::Metric => "km".to_string(),
    });
    let mut calories = use_signal(String::new);
    let mut notes = use_signal(String::new);
    // Imported Health Connect biometrics — surfaced transparently with explicit
    // opt-in toggles so sensitive health telemetry is never silently published publicly.
    let mut hc_source = use_signal(|| Option::<String>::None);
    let mut hc_avg_heart_rate = use_signal(|| 0u32);
    let mut hc_max_heart_rate = use_signal(|| 0u32);
    let mut hc_steps = use_signal(|| 0u32);
    let mut hc_elevation_gain = use_signal(|| 0.0f64);
    let mut hc_start_time = use_signal(|| 0u64);
    let mut include_hc_heart_rate = use_signal(|| false);
    let mut include_hc_steps = use_signal(|| false);
    let mut include_hc_elevation = use_signal(|| false);
    let mut include_hc_start_time = use_signal(|| false);
    let mut include_hc_source = use_signal(|| false);
    let mut is_publishing = use_signal(|| false);
    let mut error_message = use_signal(|| Option::<String>::None);

    let content_hash = use_memo(move || {
        calculate_multi_hash(&[
            exercise.read().code(),
            &title.read(),
            &hours.read(),
            &minutes.read(),
            &seconds.read(),
            &distance.read(),
            &distance_unit.read(),
            &calories.read(),
            &notes.read(),
        ])
    });
    let unsaved = use_unsaved_changes(content_hash);

    let can_publish = use_memo(move || {
        duration_seconds(&hours.read(), &minutes.read(), &seconds.read()) > 0
            && !*is_publishing.read()
            && *HAS_SIGNER.read()
    });

    let handle_publish = move |_| {
        if !*can_publish.read() {
            return;
        }
        let exercise_val = *exercise.read();
        let title_val = title.read().clone();
        let duration_val = duration_seconds(&hours.read(), &minutes.read(), &seconds.read());
        let distance_val = distance.read().parse::<f64>().ok().filter(|d| *d > 0.0);
        let unit_val = distance_unit.read().clone();
        let calories_val = calories.read().parse::<u32>().ok();
        let notes_val = notes.read().clone();
        let source_val = if *include_hc_source.read() {
            hc_source.read().clone()
        } else {
            None
        };
        let avg_hr = if *include_hc_heart_rate.read() {
            *hc_avg_heart_rate.read()
        } else {
            0
        };
        let max_hr = if *include_hc_heart_rate.read() {
            *hc_max_heart_rate.read()
        } else {
            0
        };
        let steps = if *include_hc_steps.read() {
            *hc_steps.read()
        } else {
            0
        };
        let elevation = if *include_hc_elevation.read() {
            *hc_elevation_gain.read()
        } else {
            0.0
        };
        let start_time = if *include_hc_start_time.read() {
            *hc_start_time.read()
        } else {
            0
        };
        is_publishing.set(true);
        error_message.set(None);
        let toast_api = toast;
        spawn(async move {
            let draft = crate::utils::nips::nip101e::WorkoutDraft {
                exercise: exercise_val,
                duration_seconds: duration_val,
                notes: notes_val,
                title: if title_val.trim().is_empty() {
                    None
                } else {
                    Some(title_val)
                },
                source: source_val,
                distance: distance_val.map(|d| (d, unit_val.clone())),
                calories: calories_val,
                avg_heart_rate: if avg_hr > 0 { Some(avg_hr) } else { None },
                max_heart_rate: if max_hr > 0 { Some(max_hr) } else { None },
                steps: if steps > 0 { Some(steps) } else { None },
                elevation_gain_meters: if elevation > 0.0 {
                    Some(elevation)
                } else {
                    None
                },
                workout_start_time: if start_time > 0 {
                    Some(start_time)
                } else {
                    None
                },
            };
            match nostr_client::publish_workout(draft).await {
                Ok(event_id) => {
                    log::info!("Workout published successfully: {}", event_id);
                    show_queued_toast(toast_api, "Workout");
                    unsaved.mark_saved(*content_hash.peek());
                    is_publishing.set(false);
                    navigator.push(Route::Workouts {});
                }
                Err(e) => {
                    log::error!("Failed to publish workout: {}", e);
                    error_message.set(Some(format!("Failed to publish: {e}")));
                    is_publishing.set(false);
                }
            }
        });
    };

    let on_workout_detected =
        move |detected: crate::components::workout::health_connect::DetectedWorkoutPrefill| {
            exercise.set(detected.exercise);
            if let Some(t) = &detected.title {
                title.set(t.clone());
            }
            let d = detected.duration_seconds;
            hours.set(if d >= 3600 {
                (d / 3600).to_string()
            } else {
                String::new()
            });
            minutes.set(if d % 3600 >= 60 || d >= 60 {
                ((d % 3600) / 60).to_string()
            } else {
                String::new()
            });
            seconds.set(if !d.is_multiple_of(60) {
                (d % 60).to_string()
            } else {
                String::new()
            });
            if let Some(meters) = detected.distance_meters.filter(|m| *m > 0.0) {
                match units::effective_units() {
                    units::WorkoutUnits::Imperial => {
                        distance_unit.set("mi".to_string());
                        let miles = meters / crate::utils::nips::nip101e::METERS_PER_MILE;
                        distance.set(format!("{miles:.2}"));
                    }
                    units::WorkoutUnits::Metric => {
                        distance_unit.set("km".to_string());
                        distance.set(format!("{:.2}", meters / 1000.0));
                    }
                }
            }
            if let Some(kcal) = detected.calories {
                calories.set(kcal.to_string());
            }
            hc_source.set(detected.source);
            hc_avg_heart_rate.set(detected.avg_heart_rate.unwrap_or(0));
            hc_max_heart_rate.set(detected.max_heart_rate.unwrap_or(0));
            hc_steps.set(detected.steps.unwrap_or(0));
            hc_elevation_gain.set(detected.elevation_gain_meters.unwrap_or(0.0));
            hc_start_time.set(detected.start_time);
            // Reset all opt-in toggles to off on every prefill so users explicitly choose
            // which biometric fields to publish publicly.
            include_hc_heart_rate.set(false);
            include_hc_steps.set(false);
            include_hc_elevation.set(false);
            include_hc_start_time.set(false);
            include_hc_source.set(false);
        };

    let has_imported_biometrics = hc_source.read().is_some()
        || *hc_avg_heart_rate.read() > 0
        || *hc_max_heart_rate.read() > 0
        || *hc_steps.read() > 0
        || *hc_elevation_gain.read() > 0.0
        || *hc_start_time.read() > 0;

    rsx! {
        ComposerShell {
            action: Some(CreateAction::Workout),
            title: "Log Workout".to_string(),
            subtitle: Some("NIP-101e · Kind 1301 · Activity record".to_string()),
            width: ComposerWidth::Compact,
            back_route: Some(Route::Workouts {}),
            submit_label: "Post Workout".to_string(),
            submitting_label: "Publishing…".to_string(),
            can_submit: *can_publish.read(),
            is_submitting: *is_publishing.read(),
            on_submit: handle_publish,
            has_unsaved_changes: *unsaved.is_dirty.read(),
            error: error_message.read().clone(),
            on_dismiss_error: move |_| error_message.set(None),

            crate::components::workout::health_connect::HealthConnectCarousel {
                on_pick: on_workout_detected,
            }

            ComposerCard {
                title: Some("Activity".to_string()),
                div { class: "flex flex-wrap gap-2",
                    for t in ExerciseType::ALL {
                        {
                            let selected = *exercise.read() == t;
                            rsx! {
                                button {
                                    key: "{t.code()}",
                                    r#type: "button",
                                    class: if selected {
                                        "px-3 py-1.5 rounded-full border-2 border-teal-500 bg-teal-500/12 text-teal-600 dark:text-teal-400 font-semibold text-xs flex items-center gap-1.5 transition cursor-pointer"
                                    } else {
                                        "px-3 py-1.5 rounded-full border border-border bg-background hover:bg-accent text-foreground text-xs font-medium flex items-center gap-1.5 transition cursor-pointer"
                                    },
                                    onclick: move |_| {
                                        if *exercise.read() != t {
                                            exercise.set(t);
                                            hc_source.set(None);
                                            hc_avg_heart_rate.set(0);
                                            hc_max_heart_rate.set(0);
                                            hc_steps.set(0);
                                            hc_elevation_gain.set(0.0);
                                            hc_start_time.set(0);
                                            include_hc_heart_rate.set(false);
                                            include_hc_steps.set(false);
                                            include_hc_elevation.set(false);
                                            include_hc_start_time.set(false);
                                            include_hc_source.set(false);
                                        }
                                    },
                                    ExerciseTypeIcon { exercise_type: Some(t), class: "w-4 h-4".to_string() }
                                    "{t.hashtag()}"
                                }
                            }
                        }
                    }
                }
                ComposerField {
                    label: "Title".to_string(),
                    input {
                        r#type: "text",
                        class: "w-full px-3.5 py-2 text-sm rounded-xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/50 transition",
                        placeholder: "Morning Run (optional)",
                        value: "{title}",
                        oninput: move |evt| title.set(evt.value()),
                    }
                }
            }

            ComposerCard {
                title: Some("Metrics".to_string()),
                ComposerField {
                    label: "Duration".to_string(),
                    required: true,
                    div { class: "grid grid-cols-3 gap-2.5",
                        div {
                            input {
                                r#type: "number",
                                class: "w-full px-3 py-2 text-sm text-center rounded-xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                placeholder: "0",
                                min: "0",
                                value: "{hours}",
                                oninput: move |evt| hours.set(evt.value()),
                            }
                            p { class: "mt-1 text-[11px] text-muted-foreground text-center", "Hours" }
                        }
                        div {
                            input {
                                r#type: "number",
                                class: "w-full px-3 py-2 text-sm text-center rounded-xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                placeholder: "0",
                                min: "0",
                                value: "{minutes}",
                                oninput: move |evt| minutes.set(evt.value()),
                            }
                            p { class: "mt-1 text-[11px] text-muted-foreground text-center", "Minutes" }
                        }
                        div {
                            input {
                                r#type: "number",
                                class: "w-full px-3 py-2 text-sm text-center rounded-xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                placeholder: "0",
                                min: "0",
                                value: "{seconds}",
                                oninput: move |evt| seconds.set(evt.value()),
                            }
                            p { class: "mt-1 text-[11px] text-muted-foreground text-center", "Seconds" }
                        }
                    }
                }
                div { class: "grid grid-cols-1 sm:grid-cols-2 gap-4",
                    ComposerField {
                        label: "Distance".to_string(),
                        div { class: "flex items-center gap-2",
                            input {
                                r#type: "number",
                                step: "0.01",
                                class: "flex-1 px-3 py-2 text-sm rounded-xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                placeholder: "5.20",
                                min: "0",
                                value: "{distance}",
                                oninput: move |evt| distance.set(evt.value()),
                            }
                            ComposerSegmentedControl {
                                compact: true,
                                options: vec![
                                    SegmentedOption::new("km", "km"),
                                    SegmentedOption::new("mi", "mi"),
                                ],
                                value: distance_unit.read().clone(),
                                on_change: move |v: String| distance_unit.set(v),
                            }
                        }
                    }
                    ComposerField {
                        label: "Calories".to_string(),
                        input {
                            r#type: "number",
                            class: "w-full px-3 py-2 text-sm rounded-xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                            placeholder: "312 (optional)",
                            min: "0",
                            value: "{calories}",
                            oninput: move |evt| calories.set(evt.value()),
                        }
                    }
                }
            }

            if has_imported_biometrics {
                ComposerCard {
                    title: Some("Imported Health Connect Biometrics (Optional)".to_string()),
                    p { class: "text-xs text-muted-foreground",
                        "Nostr workout events are public. Choose which imported biometric fields to include before posting."
                    }
                    div { class: "space-y-2 text-sm",
                        if *hc_avg_heart_rate.read() > 0 || *hc_max_heart_rate.read() > 0 {
                            label { class: "flex items-center gap-2.5 cursor-pointer",
                                input {
                                    r#type: "checkbox",
                                    checked: *include_hc_heart_rate.read(),
                                    onchange: move |evt| include_hc_heart_rate.set(evt.checked()),
                                }
                                span {
                                    "Heart rate ("
                                    if *hc_avg_heart_rate.read() > 0 {
                                        "avg {hc_avg_heart_rate} bpm"
                                    }
                                    if *hc_avg_heart_rate.read() > 0 && *hc_max_heart_rate.read() > 0 {
                                        ", "
                                    }
                                    if *hc_max_heart_rate.read() > 0 {
                                        "max {hc_max_heart_rate} bpm"
                                    }
                                    ")"
                                }
                            }
                        }
                        if *hc_steps.read() > 0 {
                            label { class: "flex items-center gap-2.5 cursor-pointer",
                                input {
                                    r#type: "checkbox",
                                    checked: *include_hc_steps.read(),
                                    onchange: move |evt| include_hc_steps.set(evt.checked()),
                                }
                                span { "Steps ({hc_steps})" }
                            }
                        }
                        if *hc_elevation_gain.read() > 0.0 {
                            label { class: "flex items-center gap-2.5 cursor-pointer",
                                input {
                                    r#type: "checkbox",
                                    checked: *include_hc_elevation.read(),
                                    onchange: move |evt| include_hc_elevation.set(evt.checked()),
                                }
                                span { {format!("Elevation gain ({:.0} m)", *hc_elevation_gain.read())} }
                            }
                        }
                        if *hc_start_time.read() > 0 {
                            label { class: "flex items-center gap-2.5 cursor-pointer",
                                input {
                                    r#type: "checkbox",
                                    checked: *include_hc_start_time.read(),
                                    onchange: move |evt| include_hc_start_time.set(evt.checked()),
                                }
                                span { "Exact workout start timestamp" }
                            }
                        }
                        if let Some(ref src) = *hc_source.read() {
                            label { class: "flex items-center gap-2.5 cursor-pointer",
                                input {
                                    r#type: "checkbox",
                                    checked: *include_hc_source.read(),
                                    onchange: move |evt| include_hc_source.set(evt.checked()),
                                }
                                span { "Source app ({src})" }
                            }
                        }
                    }
                    div { class: "pt-1",
                        button {
                            r#type: "button",
                            class: "text-xs text-muted-foreground hover:text-destructive underline cursor-pointer",
                            onclick: move |_| {
                                hc_source.set(None);
                                hc_avg_heart_rate.set(0);
                                hc_max_heart_rate.set(0);
                                hc_steps.set(0);
                                hc_elevation_gain.set(0.0);
                                hc_start_time.set(0);
                                include_hc_heart_rate.set(false);
                                include_hc_steps.set(false);
                                include_hc_elevation.set(false);
                                include_hc_start_time.set(false);
                                include_hc_source.set(false);
                            },
                            "Clear imported biometrics"
                        }
                    }
                }
            }

            ComposerCard {
                title: Some("Notes".to_string()),
                textarea {
                    class: "w-full px-3.5 py-2.5 text-sm rounded-xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/50 resize-none transition",
                    placeholder: "How did it go? Route, splits, PRs…",
                    rows: "3",
                    value: "{notes}",
                    oninput: move |evt| notes.set(evt.value()),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::duration_seconds;

    #[test]
    fn duration_seconds_computes_and_saturates_without_overflow() {
        assert_eq!(duration_seconds("1", "30", "45"), 5445);
        assert_eq!(duration_seconds(" 0 ", " 45 ", " 10 "), 2710);
        assert_eq!(duration_seconds("", "invalid", "5"), 5);
        assert_eq!(duration_seconds(&u64::MAX.to_string(), "1", "1"), u64::MAX);
        assert_eq!(
            duration_seconds("5124095576030431", "999999999999999999", "99"),
            u64::MAX
        );
    }
}
