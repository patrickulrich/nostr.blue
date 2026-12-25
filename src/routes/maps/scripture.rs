use super::*;
use crate::services::bible_api::bible_book_display_name;

#[component]
pub(super) fn ChapterLayer(
    handle: MapHandle,
    translation: String,
    book: String,
    chapter: u32,
    fit: bool,
    selection: Signal<Option<Pin>>,
    on_select: EventHandler<Pin>,
) -> Element {
    let source = book.clone();
    let data = use_resource(move || {
        let source = source.clone();
        async move {
            let context =
                crate::stores::faith_store::load_chapter_context(&source, chapter).await?;
            let pins = context
                .chapter
                .places
                .into_iter()
                .filter_map(|place| {
                    let point = Point::new(place.latitude?, place.longitude?)?;
                    Some((
                        MapPoint {
                            id: place.id,
                            name: place.name,
                            point,
                            highlight: false,
                        },
                        place.verses,
                    ))
                })
                .collect::<Vec<_>>();
            let (pins, verses): (Vec<_>, Vec<_>) = pins.into_iter().unzip();
            handle.set_points("scripture", &pins, "#b45309");
            if fit && !pins.is_empty() {
                handle.fit_points(&pins)
            }
            Ok::<_, String>((pins, verses))
        }
    });
    use_drop(move || handle.remove_layer("scripture"));
    let back = |verse| Route::FaithBibleChapter {
        translation: translation.clone(),
        book: book.clone(),
        chapter,
        verse,
    };
    let title = bible_book_display_name(&book);
    let selected = selection();
    rsx! {
        div { class: "{PANEL} pointer-events-auto p-3 space-y-2 text-sm",
            Link { class: "text-primary font-semibold", to: back(None), "← {title} {chapter}" }
            match &*data.read() {
                None => rsx! {
                    span { " · Loading places…" }
                },
                Some(Err(_)) => rsx! {
                    span { " · Chapter places unavailable" }
                },
                Some(Ok((pins, verses))) => rsx! {
                    span { " · {pins.len()} places" }
                    div { class: "flex gap-2 overflow-x-auto",
                        for (i, pin) in pins.iter().enumerate() {
                            {
                                let mut dest = Pin::new(pin.point, &pin.name);
                                dest.feature = Some(("scripture".into(), pin.id.clone()));
                                let active = selected
                                    .as_ref()
                                    .is_some_and(|p| p.point == pin.point && p.name == pin.name);
                                rsx! {
                                    div { key: "{pin.id}", class: "shrink-0",
                                        button {
                                            class: if active { PRIMARY } else { BUTTON },
                                            onclick: move |_| on_select.call(dest.clone()),
                                            "{pin.name}"
                                        }
                                        if active {
                                            div { class: "flex gap-2 text-primary mt-1",
                                                for &v in &verses[i] {
                                                    Link { to: back(Some(v)), "v.{v}" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                },
            }
        }
    }
}
