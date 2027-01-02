//! Exercise-template (`kind:33401`) and Workout-routine (`kind:33402`) detail viewer.
//!
//! Renders `kind:33401` via [`ExerciseTemplateCard`] and provides a clean read-only
//! viewer for `kind:33402` workout routine templates, resolving referenced `33401`
//! exercises through [`workout_template_cache`].

use crate::components::icons::{DumbbellIcon, ListIcon};
use crate::components::viewers::ViewerShell;
use crate::components::{ExerciseTemplateCard, RichContent, SensitiveContent};
use crate::hooks::{use_author_metadata, use_viewer_event, ViewerEventRef};
use crate::routes::Route;
use crate::stores::{profiles, workout_template_cache};
use crate::utils::format::format_relative_time_or;
use crate::utils::nip36;
use crate::utils::nips::nip101e::{self, KIND_EXERCISE_TEMPLATE};
use crate::utils::truncate_pubkey;
use dioxus::prelude::*;
use nostr_sdk::prelude::{Coordinate, Event as NostrEvent, Kind, ToBech32};

/// Addressable kind for NIP-101e workout routine templates (read-only).
const KIND_WORKOUT_ROUTINE: u16 = 33402;

#[derive(Clone, Debug, PartialEq)]
struct RoutineExerciseRef {
    coordinate: String,
    fallback_title: String,
    naddr: Option<String>,
}

fn parse_routine_exercises(event: &NostrEvent) -> Vec<RoutineExerciseRef> {
    let mut out = Vec::new();
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        let tag_name = slice.first().map(|s| s.as_str()).unwrap_or("");
        if tag_name != "exercise" && tag_name != "a" {
            continue;
        }
        let Some(coord_str) = slice.get(1).map(|s| s.as_str()) else {
            continue;
        };
        if !nip101e::is_coordinate(coord_str) {
            continue;
        }
        if out.iter().any(|e: &RoutineExerciseRef| e.coordinate == coord_str) {
            continue;
        }
        let slug = coord_str.rsplit(':').next().unwrap_or(coord_str);
        let fallback_title = nip101e::slug_to_title(slug);
        let naddr = Coordinate::parse(coord_str).ok().and_then(|c| c.to_bech32().ok());
        out.push(RoutineExerciseRef {
            coordinate: coord_str.to_string(),
            fallback_title,
            naddr,
        });
    }
    out
}

#[component]
fn RoutineExerciseRow(index: usize, item: RoutineExerciseRef) -> Element {
    let reference = item.coordinate.clone();
    use_effect(use_reactive(&reference, |r: String| {
        spawn(async move {
            workout_template_cache::fetch_template(r).await;
        });
    }));
    let _version = *workout_template_cache::WORKOUT_TEMPLATE_CACHE_VERSION.read();
    let title = workout_template_cache::cached_title(&item.coordinate)
        .unwrap_or_else(|| item.fallback_title.clone());

    let inner = rsx! {
        div { class: "flex items-center gap-3 p-3 rounded-xl bg-muted/35 border border-border/50 hover:bg-muted/60 transition",
            span { class: "w-6 h-6 rounded-full bg-primary/10 text-primary text-xs font-bold flex items-center justify-center shrink-0 tabular-nums",
                "{index + 1}"
            }
            DumbbellIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
            span { class: "text-sm font-medium text-foreground flex-1 truncate", "{title}" }
        }
    };

    if let Some(naddr) = item.naddr {
        rsx! {
            Link {
                to: Route::AddressViewer { address: naddr },
                class: "block",
                {inner}
            }
        }
    } else {
        inner
    }
}

#[component]
fn WorkoutRoutineCard(event: NostrEvent) -> Element {
    let author_pubkey = event.pubkey.to_hex();
    let author_pubkey_display = author_pubkey.clone();
    let author_metadata = use_author_metadata(author_pubkey);
    let author_name = author_metadata
        .read()
        .as_ref()
        .and_then(profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&author_pubkey_display));
    let time_ago = format_relative_time_or(event.created_at.as_secs(), "now");

    let d_tag = event
        .tags
        .iter()
        .find_map(|t| {
            let s = t.as_slice();
            (s.first().map(String::as_str) == Some("d")).then(|| s.get(1).cloned()).flatten()
        })
        .unwrap_or_default();
    let title = event
        .tags
        .iter()
        .find_map(|t| {
            let s = t.as_slice();
            (s.first().map(String::as_str) == Some("title"))
                .then(|| s.get(1).cloned())
                .flatten()
                .filter(|v| !v.trim().is_empty())
        })
        .or_else(|| {
            if d_tag.is_empty() {
                None
            } else {
                Some(nip101e::slug_to_title(&d_tag))
            }
        })
        .unwrap_or_else(|| "Workout Routine".to_string());

    let tags_list: Vec<String> = event
        .tags
        .iter()
        .filter_map(|t| {
            let s = t.as_slice();
            (s.first().map(String::as_str) == Some("t"))
                .then(|| s.get(1).cloned())
                .flatten()
                .filter(|v| !v.trim().is_empty())
        })
        .collect();
    let exercises = parse_routine_exercises(&event);
    let content_warning = nip36::get_content_warning(&event.tags);

    let body = rsx! {
        div { class: "space-y-4",
            div { class: "flex items-center gap-3",
                div { class: "w-10 h-10 rounded-full bg-primary/10 flex items-center justify-center shrink-0",
                    ListIcon { class: "w-5 h-5 text-primary".to_string() }
                }
                div { class: "flex-1 min-w-0",
                    h2 { class: "text-base font-bold text-foreground truncate", "{title}" }
                    p { class: "text-xs text-muted-foreground",
                        "{exercises.len()} "
                        {if exercises.len() == 1 { "exercise" } else { "exercises" }}
                    }
                }
            }

            if !event.content.trim().is_empty() {
                div { class: "text-sm leading-relaxed break-words",
                    RichContent {
                        content: event.content.clone(),
                        tags: event.tags.iter().cloned().collect(),
                    }
                }
            }

            if !exercises.is_empty() {
                div { class: "space-y-2 pt-1",
                    h3 { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                        "Exercises"
                    }
                    for (idx, item) in exercises.into_iter().enumerate() {
                        RoutineExerciseRow {
                            key: "routine-ex-{item.coordinate}",
                            index: idx,
                            item,
                        }
                    }
                }
            }

            if !tags_list.is_empty() {
                div { class: "flex flex-wrap gap-1.5 pt-1",
                    for tag in tags_list {
                        span {
                            key: "rt-{tag}",
                            class: "px-2 py-0.5 rounded-full bg-muted text-muted-foreground text-xs",
                            "#{tag}"
                        }
                    }
                }
            }
        }
    };

    rsx! {
        div { class: "p-4 sm:p-5 border-b border-border",
            div { class: "flex items-center gap-2 mb-4",
                span { class: "font-semibold text-sm text-foreground", "{author_name}" }
                span { class: "text-muted-foreground text-xs", "\u{b7} {time_ago}" }
                span { class: "px-2 py-0.5 rounded-full bg-primary/10 text-primary text-xs font-medium ml-auto",
                    "Routine"
                }
            }
            if let Some(reason) = content_warning {
                SensitiveContent { reason, {body} }
            } else {
                {body}
            }
        }
    }
}

#[component]
pub fn ExerciseTemplateViewer(naddr: String) -> Element {
    let viewer = use_viewer_event(Some(ViewerEventRef::Naddr(naddr)), None);
    let is_routine = use_memo(move || {
        viewer
            .event
            .read()
            .as_ref()
            .is_some_and(|ev| ev.kind == Kind::from(KIND_WORKOUT_ROUTINE))
    });
    let kind_mismatch_error = use_memo(move || {
        if let Some(err) = viewer.error.read().clone() {
            return Some(err);
        }
        if let Some(ev) = viewer.event.read().as_ref()
            && ev.kind != Kind::from(KIND_EXERCISE_TEMPLATE)
            && ev.kind != Kind::from(KIND_WORKOUT_ROUTINE)
        {
            return Some("Event is not an exercise or routine template".to_string());
        }
        None
    });

    let content = viewer
        .event
        .read()
        .clone()
        .filter(|ev| {
            ev.kind == Kind::from(KIND_EXERCISE_TEMPLATE)
                || ev.kind == Kind::from(KIND_WORKOUT_ROUTINE)
        })
        .map(|event| {
            if event.kind == Kind::from(KIND_WORKOUT_ROUTINE) {
                rsx! { WorkoutRoutineCard { event } }
            } else {
                rsx! { ExerciseTemplateCard { event } }
            }
        });

    let title = if *is_routine.read() {
        "Workout Routine"
    } else {
        "Exercise Template"
    };
    let what = if *is_routine.read() {
        "workout routine"
    } else {
        "exercise template"
    };

    rsx! {
        ViewerShell {
            back_to: Route::Workouts {},
            back_label: "Back to Workouts".to_string(),
            title: title.to_string(),
            what: what.to_string(),
            not_found_picture: String::new(),
            on_retry: Some(viewer.refresh),
            loading: viewer.loading,
            error: ReadSignal::from(kind_mismatch_error),
            content,
        }
    }
}
