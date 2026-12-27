//! ReviewForm component — Kind 31555 product review composer using semantic tokens & SVG icons.
//!
//! Primary `thumb` rating is binary (`1.0` positive, `0.0` negative) and optional
//! category ratings are collected as 1..=5 stars and published as fractional `0..=1` scores.

use crate::components::icons::{CheckCircleIcon, StarFilledIcon, StarIcon, XCircleIcon};
use crate::stores::shop_store::publish_review;
use dioxus::prelude::*;

#[derive(Props, Clone, PartialEq)]
pub struct ReviewFormProps {
    pub product_coordinate: String,
    #[props(default)]
    pub on_submitted: Option<EventHandler<()>>,
}

#[component]
fn ThumbRating(
    value: Option<bool>,
    on_change: EventHandler<Option<bool>>,
    label: String,
) -> Element {
    rsx! {
        div { class: "flex flex-wrap items-center gap-3",
            span { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground w-24",
                "{label}"
            }
            div { class: "flex gap-2",
                button {
                    r#type: "button",
                    class: if matches!(value, Some(true)) {
                        "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl text-xs font-semibold border border-emerald-500/60 bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 transition cursor-pointer"
                    } else {
                        "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl text-xs font-medium border border-border bg-background text-muted-foreground hover:text-foreground hover:border-emerald-500/40 transition cursor-pointer"
                    },
                    onclick: move |_| on_change.call(Some(true)),
                    CheckCircleIcon { class: "w-4 h-4" }
                    "Recommend"
                }
                button {
                    r#type: "button",
                    class: if matches!(value, Some(false)) {
                        "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl text-xs font-semibold border border-destructive/60 bg-destructive/15 text-destructive transition cursor-pointer"
                    } else {
                        "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl text-xs font-medium border border-border bg-background text-muted-foreground hover:text-foreground hover:border-destructive/40 transition cursor-pointer"
                    },
                    onclick: move |_| on_change.call(Some(false)),
                    XCircleIcon { class: "w-4 h-4" }
                    "Not recommended"
                }
            }
        }
    }
}

#[component]
fn StarRating(value: u8, on_change: EventHandler<u8>, label: String) -> Element {
    rsx! {
        div { class: "flex items-center gap-2",
            span { class: "text-xs font-medium text-muted-foreground w-28", "{label}" }
            div { class: "flex gap-1",
                for i in 1..=5u8 {
                    button {
                        key: "{label}-{i}",
                        r#type: "button",
                        aria_label: "{label} {i} of 5 stars",
                        class: "p-0.5 hover:scale-110 transition cursor-pointer",
                        onclick: move |_| on_change.call(i),
                        if i <= value {
                            StarFilledIcon { class: "w-5 h-5 text-amber-500" }
                        } else {
                            StarIcon { class: "w-5 h-5 text-muted-foreground/40 hover:text-amber-400" }
                        }
                    }
                }
            }
        }
    }
}

#[component]
pub fn ReviewForm(props: ReviewFormProps) -> Element {
    let mut thumb = use_signal(|| None::<bool>);
    let mut value_rating = use_signal(|| 0u8);
    let mut quality_rating = use_signal(|| 0u8);
    let mut delivery_rating = use_signal(|| 0u8);
    let mut communication_rating = use_signal(|| 0u8);
    let mut content = use_signal(String::new);
    let mut submitting = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let mut show_categories = use_signal(|| false);
    let can_submit = thumb.read().is_some() && !*submitting.read();

    rsx! {
        div { class: "bg-card border border-border/80 rounded-2xl p-4 space-y-4",
            h3 { class: "text-sm font-bold text-foreground", "Write a Review" }
            ThumbRating {
                value: *thumb.read(),
                on_change: move |v| thumb.set(v),
                label: "Overall *".to_string(),
            }
            button {
                r#type: "button",
                class: "text-xs font-medium text-primary hover:underline cursor-pointer",
                onclick: move |_| show_categories.with_mut(|s| *s = !*s),
                if *show_categories.read() {
                    "Hide category ratings"
                } else {
                    "Add category ratings (optional)"
                }
            }
            if *show_categories.read() {
                div { class: "space-y-2 pl-3 border-l-2 border-border",
                    StarRating {
                        value: *value_rating.read(),
                        on_change: move |v| value_rating.set(v),
                        label: "Value".to_string(),
                    }
                    StarRating {
                        value: *quality_rating.read(),
                        on_change: move |v| quality_rating.set(v),
                        label: "Quality".to_string(),
                    }
                    StarRating {
                        value: *delivery_rating.read(),
                        on_change: move |v| delivery_rating.set(v),
                        label: "Delivery".to_string(),
                    }
                    StarRating {
                        value: *communication_rating.read(),
                        on_change: move |v| communication_rating.set(v),
                        label: "Communication".to_string(),
                    }
                }
            }
            textarea {
                class: "w-full h-24 px-3 py-2 bg-background border border-border rounded-xl focus:outline-hidden focus:ring-2 focus:ring-primary/50 focus:border-primary resize-none text-sm text-foreground placeholder:text-muted-foreground",
                placeholder: "Share your experience with this product... (optional)",
                value: "{content}",
                oninput: move |e| content.set(e.value()),
            }
            if let Some(err) = error.read().as_ref() {
                div { class: "text-xs text-destructive", "{err}" }
            }
            {
                let coord = props.product_coordinate.clone();
                let on_submitted = props.on_submitted;
                rsx! {
                    button {
                        r#type: "button",
                        class: "w-full py-2.5 bg-primary hover:bg-primary/90 text-primary-foreground rounded-xl text-sm font-semibold transition disabled:opacity-50 cursor-pointer",
                        disabled: !can_submit,
                        onclick: move |_| {
                            submitting.set(true);
                            error.set(None);
                            let coord = coord.clone();
                            let thumb_val = *thumb.read();
                            let overall = thumb_val.map(|t| if t { 1.0 } else { 0.0 }).unwrap_or(0.0);
                            let to_score = |stars: u8| -> Option<f64> {
                                if stars > 0 { Some(stars as f64 / 5.0) } else { None }
                            };
                            let value = to_score(*value_rating.read());
                            let quality = to_score(*quality_rating.read());
                            let delivery = to_score(*delivery_rating.read());
                            let communication = to_score(*communication_rating.read());
                            let review_content = content.read().clone();
                            spawn(async move {
                                match publish_review(
                                    &coord,
                                    overall,
                                    review_content,
                                    value,
                                    quality,
                                    delivery,
                                    communication,
                                )
                                .await
                                {
                                    Ok(_) => {
                                        thumb.set(None);
                                        value_rating.set(0);
                                        quality_rating.set(0);
                                        delivery_rating.set(0);
                                        communication_rating.set(0);
                                        content.set(String::new());
                                        show_categories.set(false);
                                        if let Some(handler) = on_submitted {
                                            handler.call(());
                                        }
                                    }
                                    Err(e) => {
                                        error.set(Some(e));
                                    }
                                }
                                submitting.set(false);
                            });
                        },
                        if *submitting.read() {
                            "Submitting..."
                        } else {
                            "Submit Review"
                        }
                    }
                }
            }
        }
    }
}
