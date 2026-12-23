//! Mainstream Star Ratings & Reviews UI (`kind 34259`)
//!
//! Clean, approachable star ratings for Recipes, Places, Marketplace Products, Books, and
//! `/attestations` inspection — zero technical jargon.
#![allow(dead_code)]

use crate::components::icons::XIcon;
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::{AuthorHeader, Modal, WotAuthorCue};
use crate::hooks::{use_author_metadata, use_stale_guard};
use crate::stores::nostr_client::HAS_SIGNER;
use crate::stores::social::ratings_store::{
    fetch_ratings_for_target, get_rating_aggregate_tracked, get_ratings_tracked,
    publish_entity_rating,
};
use crate::utils::format::{format_npub_short, format_relative_time_or};
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use nostrblue_protocol::ratings::{EntityRatingRecord, RatingMark};
use std::time::Duration;

/// Crisp SVG 5-star row (supports read-only display or interactive rating input).
#[component]
pub fn StarRatingRow(
    rating: f64,
    #[props(default = "w-4 h-4".to_string())] size_class: String,
    #[props(default)] on_select: Option<EventHandler<f64>>,
) -> Element {
    let interactive = on_select.is_some();
    rsx! {
        div { class: "inline-flex items-center gap-0.5",
            for i in 1..=5 {
                {
                    let filled = rating >= (i as f64) - 0.25;
                    let star_val = i as f64;
                    let cls = if filled {
                        format!("{size_class} text-amber-500 fill-amber-500")
                    } else {
                        format!("{size_class} text-muted-foreground/35")
                    };
                    if let Some(handler) = on_select {
                        rsx! {
                            button {
                                key: "star-{i}",
                                r#type: "button",
                                class: "p-0.5 rounded hover:scale-110 transition-transform cursor-pointer",
                                title: "{i} star(s)",
                                onclick: move |_| handler.call(star_val),
                                StarSvg { class: cls }
                            }
                        }
                    } else {
                        rsx! {
                            span { key: "star-{i}", class: if interactive { "cursor-pointer" } else { "" },
                                StarSvg { class: cls }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn StarSvg(class: String) -> Element {
    rsx! {
        svg {
            "aria-hidden": "true",
            class: "{class}",
            view_box: "0 0 24 24",
            fill: "currentColor",
            stroke: "currentColor",
            stroke_width: "1.5",
            path {
                stroke_linecap: "round",
                stroke_linejoin: "round",
                d: "M11.48 3.499a.562.562 0 011.04 0l2.125 5.111a.563.563 0 00.475.345l5.518.442c.499.04.701.663.321.988l-4.204 3.602a.563.563 0 00-.182.557l1.285 5.385a.562.562 0 01-.84.61l-4.725-2.885a.563.563 0 00-.586 0L6.982 20.54a.562.562 0 01-.84-.61l1.285-5.386a.562.562 0 00-.182-.557l-4.204-3.602a.563.563 0 01.321-.988l5.518-.442a.563.563 0 00.475-.345L11.48 3.5z",
            }
        }
    }
}

/// Compact inline rating bar (`4.8 ★ (12) · Rate`) that lazily fetches `kind 34259` ratings.
#[component]
pub fn EntityRatingSummary(
    mark: RatingMark,
    target: String,
    #[props(default)] target_title: Option<String>,
    #[props(default)] target_event_id: Option<String>,
    #[props(default)] target_kind: Option<u16>,
    #[props(default)] target_author_pubkey: Option<String>,
    #[props(default = true)] fetch_on_mount: bool,
) -> Element {
    let mut show_modal = use_signal(|| false);
    let guard = use_stale_guard();
    let mark_for_fetch = mark.clone();
    let target_for_fetch = target.clone();

    use_effect(use_reactive((&target_for_fetch, &fetch_on_mount), move |(t, fetch)| {
        if !fetch || t.is_empty() {
            return;
        }
        let stamp = guard.bump();
        let m = mark_for_fetch.clone();
        spawn(async move {
            let _ = fetch_ratings_for_target(&m, &t).await;
            let _ = stamp;
        });
    }));

    let agg = get_rating_aggregate_tracked(&mark, &target);

    rsx! {
        div { class: "inline-flex items-center gap-2 flex-wrap",
            if let Some(avg) = agg.average_stars {
                div { class: "inline-flex items-center gap-1.5",
                    StarRatingRow { rating: avg, size_class: "w-3.5 h-3.5".to_string() }
                    span { class: "text-xs font-semibold text-foreground", {format!("{avg:.1}")} }
                    span { class: "text-xs text-muted-foreground", "({agg.star_count})" }
                }
            }
            if *HAS_SIGNER.read() {
                button {
                    r#type: "button",
                    class: "px-2.5 py-1 rounded-full text-xs font-medium border border-border bg-background hover:bg-accent text-foreground transition cursor-pointer",
                    onclick: move |e: MouseEvent| {
                        e.stop_propagation();
                        show_modal.set(true);
                    },
                    if agg.star_count > 0 { "Rate" } else { "Be first to rate" }
                }
            }
        }
        if *show_modal.read() {
            RateEntityModal {
                mark: mark.clone(),
                target: target.clone(),
                target_title: target_title.clone(),
                target_event_id: target_event_id.clone(),
                target_kind,
                target_author_pubkey: target_author_pubkey.clone(),
                on_close: move |_| show_modal.set(false),
            }
        }
    }
}

/// Review list section rendering all `kind 34259` reviews for a target.
#[component]
pub fn EntityRatingsList(mark: RatingMark, target: String) -> Element {
    let ratings = get_ratings_tracked(&mark, &target);
    if ratings.is_empty() {
        return rsx! {
            p { class: "text-xs text-muted-foreground", "No ratings yet." }
        };
    }
    rsx! {
        div { class: "space-y-2.5",
            for rec in ratings {
                EntityRatingCard { key: "{rec.event_id}", rating: rec }
            }
        }
    }
}

#[component]
pub fn EntityRatingCard(rating: EntityRatingRecord) -> Element {
    let meta = use_author_metadata(rating.pubkey.clone());
    let name = meta
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| format_npub_short(&rating.pubkey));
    let pic = meta.read().as_ref().and_then(|m| m.picture.clone());
    let rel_time = format_relative_time_or(rating.created_at, "just now");

    rsx! {
        div { class: "p-3.5 rounded-xl border border-border/70 bg-card space-y-2",
            div { class: "flex items-start justify-between gap-2",
                AuthorHeader {
                    pubkey: rating.pubkey.clone(),
                    name,
                    picture: pic,
                    avatar_class: "w-7 h-7 rounded-full".to_string(),
                    badge: Some(rsx! { WotAuthorCue { author_pubkey: rating.pubkey.clone() } }),
                    subtitle: Some(rsx! {
                        span { class: "text-[11px] text-muted-foreground", "{rel_time}" }
                    }),
                }
                if let Some(stars) = rating.stars {
                    StarRatingRow { rating: stars, size_class: "w-3.5 h-3.5".to_string() }
                }
            }
            if !rating.content.is_empty() {
                p { class: "text-sm text-foreground/90 whitespace-pre-wrap break-words",
                    "{rating.content}"
                }
            }
        }
    }
}

/// Interactive star-rating & review composer modal (`kind 34259`).
#[component]
pub fn RateEntityModal(
    mark: RatingMark,
    target: String,
    #[props(default)] target_title: Option<String>,
    #[props(default)] target_event_id: Option<String>,
    #[props(default)] target_kind: Option<u16>,
    #[props(default)] target_author_pubkey: Option<String>,
    on_close: EventHandler<()>,
) -> Element {
    let open = use_signal(|| true);
    let mut stars = use_signal(|| 5.0f64);
    let mut review = use_signal(String::new);
    let mut submitting = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let toast = consume_toast();

    let handle_submit = move |_| {
        if *submitting.peek() {
            return;
        }
        let s = *stars.read();
        let text = review.read().clone();
        let m = mark.clone();
        let tgt = target.clone();
        let eid = target_event_id.clone();
        let author = target_author_pubkey.clone();
        let t = toast;
        submitting.set(true);
        error.set(None);
        spawn(async move {
            match publish_entity_rating(
                m,
                &tgt,
                s,
                text,
                eid.as_deref(),
                target_kind,
                author.as_deref(),
            )
            .await
            {
                Ok(_) => {
                    t.success(
                        "Rating published".to_string(),
                        ToastOptions::new()
                            .description(format!("Rated {s:.0}/5 stars"))
                            .duration(Duration::from_secs(2))
                            .permanent(false),
                    );
                    submitting.set(false);
                    on_close.call(());
                }
                Err(e) => {
                    error.set(Some(e));
                    submitting.set(false);
                }
            }
        });
    };

    rsx! {
        Modal {
            open,
            size: ModalSize::Md,
            class: "bg-background p-5 sm:p-6 mx-4".to_string(),
            on_close: Some(EventHandler::new(move |_| on_close.call(()))),
            div { class: "space-y-4",
                div { class: "flex items-start justify-between gap-2",
                    div {
                        DialogTitle { class: "text-lg font-bold",
                            if let Some(ref t) = target_title {
                                "Rate \"{t}\""
                            } else {
                                "Rate & Review"
                            }
                        }
                        p { class: "text-xs text-muted-foreground mt-0.5",
                            "Publishes a public kind 34259 rating you can update anytime."
                        }
                    }
                    button {
                        r#type: "button",
                        class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground",
                        onclick: move |_| on_close.call(()),
                        XIcon { class: "w-4 h-4".to_string() }
                    }
                }

                div { class: "flex flex-col items-center gap-2 py-2",
                    StarRatingRow {
                        rating: *stars.read(),
                        size_class: "w-8 h-8".to_string(),
                        on_select: Some(EventHandler::new(move |val: f64| stars.set(val))),
                    }
                    span { class: "text-xs font-semibold text-muted-foreground",
                        {format!("{:.0} out of 5 stars", *stars.read())}
                    }
                }

                div {
                    label { class: "block text-xs font-semibold uppercase tracking-wide text-muted-foreground mb-1.5",
                        "Review (optional)"
                    }
                    textarea {
                        class: "w-full px-3 py-2 text-sm border border-border rounded-lg bg-background resize-none focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                        rows: "3",
                        placeholder: "Share what stood out, tips, or notes for others...",
                        value: "{review}",
                        oninput: move |e| review.set(e.value()),
                    }
                }

                if let Some(ref err) = *error.read() {
                    p { class: "text-xs text-destructive font-medium", "{err}" }
                }

                div { class: "flex justify-end gap-2 pt-2 border-t border-border/60",
                    button {
                        r#type: "button",
                        class: "px-3.5 py-1.5 text-sm text-muted-foreground hover:text-foreground cursor-pointer",
                        disabled: *submitting.read(),
                        onclick: move |_| on_close.call(()),
                        "Cancel"
                    }
                    button {
                        r#type: "button",
                        class: "px-4 py-1.5 text-sm font-semibold rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                        disabled: *submitting.read(),
                        onclick: handle_submit,
                        if *submitting.read() { "Publishing..." } else { "Publish Rating" }
                    }
                }
            }
        }
    }
}
