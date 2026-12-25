//! Biblical People, Places & Events Context Panel (`theographic` + `history-globe`).
//!
//! Displays everyone, every geographic location (with coordinates), and every
//! historical event occurring in the active chapter, with clickable entity
//! detail modals and cross-chapter verse references.
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::Modal;
use crate::hooks::use_stale_guard;
use crate::routes::{MapQuery, Route};
use nostrblue_protocol::places::Point;
use crate::services::bible_api::{
    bible_book_display_name, format_biblical_year, normalize_bible_book_id,
    ChapterEntitiesResponse, EntityDetail, EntityRef, EntityVerseRef,
};
use crate::stores::faith_store;
use dioxus::prelude::*;

#[component]
pub fn BibleContextPanel(
    translation: String,
    book: String,
    chapter: u32,
    #[props(default)] on_jump_verse: Option<EventHandler<u32>>,
) -> Element {
    let mut data: Signal<Option<Result<ChapterEntitiesResponse, String>>> = use_signal(|| None);
    let mut loading = use_signal(|| false);
    let mut subtab = use_signal(|| "all"); // "all" | "people" | "places" | "events"
    let mut selected_entity: Signal<Option<(String, String, String)>> = use_signal(|| None); // (type, name, api_link)
    let mut entity_detail: Signal<Option<Result<EntityDetail, String>>> = use_signal(|| None);
    let mut loading_detail = use_signal(|| false);
    let stale = use_stale_guard();
    let detail_stale = use_stale_guard();

    use_effect(use_reactive((&book, &chapter), move |(b, ch)| {
        let stamp = stale.bump();
        loading.set(true);
        data.set(None);
        spawn(async move {
            let res = faith_store::load_chapter_context(&b, ch).await;
            if stale.is_stale(stamp) {
                return;
            }
            data.set(Some(res));
            loading.set(false);
        });
    }));

    let mut open_detail = move |entity_type: String, name: String, api_link: String| {
        if api_link.is_empty() {
            return;
        }
        selected_entity.set(Some((entity_type.clone(), name, api_link.clone())));
        entity_detail.set(None);
        loading_detail.set(true);
        let stamp = detail_stale.bump();
        spawn(async move {
            let res = faith_store::load_entity_detail(&entity_type, &api_link).await;
            if detail_stale.is_stale(stamp) {
                return;
            }
            entity_detail.set(Some(res));
            loading_detail.set(false);
        });
    };

    rsx! {
        div { class: "space-y-4",
            if *loading.read() {
                div { class: "space-y-3 animate-pulse",
                    for i in 0..4 {
                        div { key: "{i}", class: "h-16 bg-muted rounded-xl" }
                    }
                }
            } else {
                match &*data.read() {
                    None => rsx! {},
                    Some(Err(err)) => rsx! {
                        div { class: "text-center py-8 space-y-1",
                            p { class: "text-sm font-medium text-muted-foreground", "Historical context is unavailable for this chapter." }
                            p { class: "text-xs text-muted-foreground/80", "{err}" }
                        }
                    },
                    Some(Ok(resp)) => {
                        let people = &resp.chapter.people;
                        let places = &resp.chapter.places;
                        let mapped = places.iter()
                            .filter_map(|p| Point::new(p.latitude?, p.longitude?))
                            .count();
                        let events = &resp.chapter.events;
                        let active = *subtab.read();
                        rsx! {
                            div { class: "flex flex-wrap gap-1.5",
                                for (id, label, count) in [
                                    ("all", "All", people.len() + places.len() + events.len()),
                                    ("people", "People", people.len()),
                                    ("places", "Places", places.len()),
                                    ("events", "Events", events.len()),
                                ] {
                                    button {
                                        key: "{id}",
                                        r#type: "button",
                                        class: if active == id {
                                            "px-3 py-1 rounded-full text-xs font-semibold bg-primary text-primary-foreground transition"
                                        } else {
                                            "px-3 py-1 rounded-full text-xs font-medium bg-muted text-muted-foreground hover:text-foreground transition"
                                        },
                                        onclick: move |_| subtab.set(id),
                                        "{label} ({count})"
                                    }
                                }
                            }

                            if (active == "all" || active == "people") && !people.is_empty() {
                                div { class: "space-y-2",
                                    h4 { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                                        "People in this Chapter"
                                    }
                                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2",
                                        for person in people.iter() {
                                            {
                                                let link = person.api_link.clone();
                                                let name = person.name.clone();
                                                let years = match (person.birth_year, person.death_year) {
                                                    (Some(b), Some(d)) => Some(format!("{} – {}", format_biblical_year(b), format_biblical_year(d))),
                                                    (Some(b), None) => Some(format!("b. {}", format_biblical_year(b))),
                                                    (None, Some(d)) => Some(format!("d. {}", format_biblical_year(d))),
                                                    (None, None) => None,
                                                };
                                                rsx! {
                                                    div {
                                                        key: "person-{person.id}",
                                                        class: "p-3 rounded-xl bg-card border border-border/70 hover:border-primary/40 transition space-y-1.5",
                                                        div { class: "flex items-center justify-between gap-2",
                                                            button {
                                                                r#type: "button",
                                                                class: "text-sm font-semibold text-foreground hover:text-primary text-left truncate",
                                                                onclick: move |_| open_detail("people".to_string(), name.clone(), link.clone()),
                                                                "{person.name}"
                                                            }
                                                            if let Some(ref yrs) = years {
                                                                span { class: "text-[11px] text-muted-foreground shrink-0", "{yrs}" }
                                                            }
                                                        }
                                                        if !person.verses.is_empty() {
                                                            div { class: "flex flex-wrap gap-1",
                                                                for &v in person.verses.iter().take(10) {
                                                                    button {
                                                                        key: "pv-{person.id}-{v}",
                                                                        r#type: "button",
                                                                        class: "px-1.5 py-0.5 text-[10px] rounded bg-muted text-muted-foreground hover:bg-primary/15 hover:text-primary transition",
                                                                        onclick: move |_| {
                                                                            if let Some(cb) = on_jump_verse {
                                                                                cb.call(v);
                                                                            }
                                                                        },
                                                                        "v.{v}"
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

                            if (active == "all" || active == "places") && !places.is_empty() {
                                div { class: "space-y-2",
                                    div { class: "flex items-center justify-between gap-2",
                                        h4 { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                                            "Places & Geography"
                                        }
                                        if mapped > 0 {
                                            Link {
                                                class: "text-xs font-medium text-primary hover:underline",
                                                to: Route::Maps { query: MapQuery::scripture(&translation, &book, chapter, None) },
                                                "Map all ({mapped})"
                                            }
                                        }
                                    }
                                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2",
                                        for place in places.iter() {
                                            {
                                                let link = place.api_link.clone();
                                                let name = place.name.clone();
                                                let coords = match (place.latitude, place.longitude) {
                                                    (Some(lat), Some(lon)) => Some((lat, lon)),
                                                    _ => None,
                                                };
                                                rsx! {
                                                    div {
                                                        key: "place-{place.id}",
                                                        class: "p-3 rounded-xl bg-card border border-border/70 hover:border-primary/40 transition space-y-1.5",
                                                        div { class: "flex items-center justify-between gap-2",
                                                            button {
                                                                r#type: "button",
                                                                class: "text-sm font-semibold text-foreground hover:text-primary text-left truncate",
                                                                onclick: move |_| open_detail("places".to_string(), name.clone(), link.clone()),
                                                                "{place.name}"
                                                            }
                                                            if let Some(ref ftype) = place.feature_type {
                                                                span { class: "text-[10px] px-1.5 py-0.5 rounded-full bg-emerald-500/10 text-emerald-700 dark:text-emerald-300 shrink-0",
                                                                    "{ftype}"
                                                                }
                                                            }
                                                        }
                                                        if let Some((lat, lon)) = coords && let Some(point) = Point::new(lat, lon) {
                                                            div { class: "flex items-center justify-between text-[11px] text-muted-foreground",
                                                                span { class: "font-mono", "{lat:.3}°, {lon:.3}°" }
                                                                Link {
                                                                    to: Route::Maps {
                                                                        query: MapQuery::scripture(&translation, &book, chapter, Some((point, &place.name))),
                                                                    },
                                                                    class: "text-primary hover:underline",
                                                                    "Open in Maps"
                                                                }
                                                            }
                                                        }
                                                        if !place.verses.is_empty() {
                                                            div { class: "flex flex-wrap gap-1",
                                                                for &v in place.verses.iter().take(10) {
                                                                    button {
                                                                        key: "plv-{place.id}-{v}",
                                                                        r#type: "button",
                                                                        class: "px-1.5 py-0.5 text-[10px] rounded bg-muted text-muted-foreground hover:bg-primary/15 hover:text-primary transition",
                                                                        onclick: move |_| {
                                                                            if let Some(cb) = on_jump_verse {
                                                                                cb.call(v);
                                                                            }
                                                                        },
                                                                        "v.{v}"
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

                            if (active == "all" || active == "events") && !events.is_empty() {
                                div { class: "space-y-2",
                                    h4 { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                                        "Events & Timeline"
                                    }
                                    div { class: "space-y-2",
                                        for event in events.iter() {
                                            {
                                                let link = event.api_link.clone();
                                                let name = event.name.clone();
                                                rsx! {
                                                    div {
                                                        key: "event-{event.id}",
                                                        class: "p-3 rounded-xl bg-card border border-border/70 hover:border-primary/40 transition flex items-start justify-between gap-3",
                                                        div { class: "min-w-0 space-y-1",
                                                            button {
                                                                r#type: "button",
                                                                class: "text-sm font-semibold text-foreground hover:text-primary text-left",
                                                                onclick: move |_| open_detail("events".to_string(), name.clone(), link.clone()),
                                                                "{event.name}"
                                                            }
                                                            if !event.verses.is_empty() {
                                                                div { class: "flex flex-wrap gap-1",
                                                                    for &v in event.verses.iter().take(10) {
                                                                        button {
                                                                            key: "ev-{event.id}-{v}",
                                                                            r#type: "button",
                                                                            class: "px-1.5 py-0.5 text-[10px] rounded bg-muted text-muted-foreground hover:bg-primary/15 hover:text-primary transition",
                                                                            onclick: move |_| {
                                                                                if let Some(cb) = on_jump_verse {
                                                                                    cb.call(v);
                                                                                }
                                                                            },
                                                                            "v.{v}"
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                        if let Some(ref date) = event.start_date {
                                                            span { class: "text-xs font-mono text-muted-foreground shrink-0", "{date}" }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            if people.is_empty() && places.is_empty() && events.is_empty() {
                                div { class: "text-center py-8 text-sm text-muted-foreground",
                                    "No historical people, places, or events recorded for this chapter."
                                }
                            }

                            p { class: "text-[11px] text-muted-foreground pt-2 border-t border-border/60",
                                "Theographic Bible Metadata (CC BY-SA 4.0) · History Globe Places (CC BY 4.0)."
                            }
                        }
                    }
                }
            }

            if let Some((_, ref entity_title, _)) = *selected_entity.read() {
                EntityDetailModal {
                    title: entity_title.clone(),
                    book: book.clone(),
                    chapter,
                    translation: translation.clone(),
                    loading: *loading_detail.read(),
                    detail: entity_detail.read().clone(),
                    on_open_ref: move |eref: EntityRef| {
                        if let Some(link) = eref.api_link {
                            open_detail(
                                eref.entity_type,
                                eref.name.unwrap_or(eref.id),
                                link,
                            );
                        }
                    },
                    on_close: move |_| selected_entity.set(None),
                }
            }
        }
    }
}

#[component]
fn EntityDetailModal(
    title: String,
    book: String,
    chapter: u32,
    translation: String,
    loading: bool,
    detail: Option<Result<EntityDetail, String>>,
    on_open_ref: EventHandler<EntityRef>,
    on_close: EventHandler<()>,
) -> Element {
    let open = use_signal(|| true);
    rsx! {
        Modal {
            open,
            size: ModalSize::Md,
            class: "max-h-[82vh] overflow-hidden flex flex-col".to_string(),
            on_close: Some(EventHandler::new(move |_| on_close.call(()))),
            div { class: "flex items-center justify-between p-4 border-b border-border shrink-0",
                DialogTitle { class: "text-lg font-bold truncate", "{title}" }
                button {
                    r#type: "button",
                    class: "p-1 hover:bg-accent rounded-lg transition",
                    aria_label: "Close",
                    onclick: move |_| on_close.call(()),
                    crate::components::icons::XMarkAlt2Icon { class: "w-5 h-5".to_string() }
                }
            }
            div { class: "p-4 overflow-y-auto scrollbar-styled space-y-4 text-sm",
                if loading {
                    div { class: "space-y-3 animate-pulse",
                        div { class: "h-4 bg-muted rounded w-2/3" }
                        div { class: "h-20 bg-muted rounded" }
                        div { class: "h-16 bg-muted rounded" }
                    }
                } else {
                    match detail {
                        None => rsx! {},
                        Some(Err(err)) => rsx! {
                            p { class: "text-destructive text-sm", "Failed to load details: {err}" }
                        },
                        Some(Ok(EntityDetail::Person(p))) => rsx! {
                            div { class: "space-y-3",
                                if !p.also_called.is_empty() {
                                    p { class: "text-xs text-muted-foreground",
                                        "Also called: "
                                        span { class: "text-foreground", "{p.also_called.join(\", \")}" }
                                    }
                                }
                                for para in p.description.iter() {
                                    p { class: "leading-relaxed text-foreground/90", "{para}" }
                                }
                                EntityRefRow { label: "Father", items: p.father, on_pick: on_open_ref }
                                EntityRefRow { label: "Mother", items: p.mother, on_pick: on_open_ref }
                                EntityRefRow { label: "Spouse(s)", items: p.partners, on_pick: on_open_ref }
                                EntityRefRow { label: "Children", items: p.children, on_pick: on_open_ref }
                                EntityRefRow { label: "Events", items: p.events, on_pick: on_open_ref }
                                VerseRefsSection { translation: translation.clone(), refs: p.references, on_close }
                            }
                        },
                        Some(Ok(EntityDetail::Place(pl))) => rsx! {
                            div { class: "space-y-3",
                                if let (Some(lat), Some(lon)) = (pl.latitude, pl.longitude) && let Some(point) = Point::new(lat, lon) {
                                    crate::components::map::MiniMap {
                                        key: "{lat}-{lon}",
                                        point,
                                        label: title.clone(),
                                        query: MapQuery::scripture(&translation, &book, chapter, Some((point, &title))),
                                    }
                                    p { class: "text-xs text-muted-foreground font-mono", "{lat:.4}°, {lon:.4}°" }
                                }
                                for para in pl.description.iter() {
                                    p { class: "leading-relaxed text-foreground/90", "{para}" }
                                }
                                if let Some(ref c) = pl.comment {
                                    p { class: "text-xs text-muted-foreground italic", "{c}" }
                                }
                                EntityRefRow { label: "Events Here", items: pl.events, on_pick: on_open_ref }
                                EntityRefRow { label: "People Associated", items: pl.people, on_pick: on_open_ref }
                                VerseRefsSection { translation: translation.clone(), refs: pl.references, on_close }
                            }
                        },
                        Some(Ok(EntityDetail::Event(ev))) => rsx! {
                            div { class: "space-y-3",
                                if let Some(ref d) = ev.start_date {
                                    p { class: "text-xs font-mono text-muted-foreground", "Date: {d}" }
                                }
                                EntityRefRow { label: "Participants", items: ev.participants, on_pick: on_open_ref }
                                EntityRefRow { label: "Locations", items: ev.locations, on_pick: on_open_ref }
                                VerseRefsSection { translation: translation.clone(), refs: ev.references, on_close }
                            }
                        },
                    }
                }
            }
        }
    }
}

#[component]
fn EntityRefRow(
    label: &'static str,
    items: Vec<EntityRef>,
    on_pick: EventHandler<EntityRef>,
) -> Element {
    if items.is_empty() {
        return rsx! {};
    }
    rsx! {
        div { class: "space-y-1",
            p { class: "text-xs font-semibold text-muted-foreground", "{label}" }
            div { class: "flex flex-wrap gap-1.5",
                for item in items.into_iter().take(12) {
                    {
                        let display = item.name.clone().unwrap_or_else(|| item.id.clone());
                        let clickable = item.api_link.is_some();
                        rsx! {
                            if clickable {
                                button {
                                    key: "{item.id}",
                                    r#type: "button",
                                    class: "px-2 py-0.5 rounded-md bg-accent/60 hover:bg-accent text-xs font-medium transition",
                                    onclick: move |_| on_pick.call(item.clone()),
                                    "{display}"
                                }
                            } else {
                                span {
                                    key: "{item.id}",
                                    class: "px-2 py-0.5 rounded-md bg-muted text-xs text-muted-foreground",
                                    "{display}"
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn VerseRefsSection(
    translation: String,
    refs: Vec<EntityVerseRef>,
    on_close: EventHandler<()>,
) -> Element {
    if refs.is_empty() {
        return rsx! {};
    }
    rsx! {
        div { class: "space-y-1.5 pt-2 border-t border-border/60",
            p { class: "text-xs font-semibold text-muted-foreground",
                "Scripture Mentions ({refs.len()})"
            }
            div { class: "flex flex-wrap gap-1.5",
                for vref in refs.into_iter().take(18) {
                    {
                        let canonical = normalize_bible_book_id(&vref.book)
                            .unwrap_or(&vref.book)
                            .to_string();
                        let label = match vref.end_verse {
                            Some(ev) if ev > vref.verse => format!(
                                "{} {}:{}-{}",
                                bible_book_display_name(&canonical),
                                vref.chapter,
                                vref.verse,
                                ev
                            ),
                            _ => format!(
                                "{} {}:{}",
                                bible_book_display_name(&canonical),
                                vref.chapter,
                                vref.verse
                            ),
                        };
                        rsx! {
                            Link {
                                key: "{canonical}-{vref.chapter}-{vref.verse}",
                                to: Route::FaithBibleChapter {
                                    translation: translation.clone(),
                                    book: canonical,
                                    chapter: vref.chapter,
                                    verse: Some(vref.verse),
                                },
                                onclick: move |_| on_close.call(()),
                                class: "px-2 py-1 rounded-md bg-muted/60 hover:bg-primary/15 hover:text-primary text-xs transition",
                                "{label}"
                            }
                        }
                    }
                }
            }
        }
    }
}
