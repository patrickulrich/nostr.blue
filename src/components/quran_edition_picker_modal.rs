use crate::components::icons::{
    CheckIcon, ChevronDownIcon, ChevronRightIcon, DownloadIcon, SearchIcon, StarFilledIcon,
    StarIcon, XIcon,
};
use crate::components::modal::{DialogTitle, ModalAnchor, ModalSize};
use crate::components::Modal;
use crate::stores::quran_store::{
    download_edition, is_favorite, is_offline_available, remove_offline_edition, toggle_favorite,
    ALL_EDITIONS, CURRENT_TRANSLATION, DOWNLOADED_EDITIONS, DOWNLOAD_IN_PROGRESS,
    FAVORITE_EDITIONS, GROUPED_EDITIONS, RECOMMENDED_TRANSLATIONS,
};
use crate::services::quran_api::Edition;
use dioxus::prelude::*;
use dioxus_signals::SetCompare;

#[component]
pub fn QuranEditionPickerModal(show: Signal<bool>, on_select: EventHandler<String>) -> Element {
    let open = use_signal(|| true);
    let mut search = use_signal(String::new);
    let mut expanded_languages: Signal<Vec<String>> = use_signal(Vec::new);

    // O(1) active-edition row highlight via Dioxus 0.7 `use_set_compare`.
    let active_compare = use_set_compare(move || CURRENT_TRANSLATION.read().clone());

    let text_editions = use_memo(move || {
        ALL_EDITIONS
            .read()
            .iter()
            .filter(|e| e.format == "text" && e.edition_type == "translation")
            .cloned()
            .collect::<Vec<Edition>>()
    });

    let search_results = use_memo(move || {
        let q = search.read().trim().to_lowercase();
        if q.len() < 2 {
            return Vec::<Edition>::new();
        }
        text_editions
            .read()
            .iter()
            .filter(|e| {
                e.identifier.to_lowercase().contains(&q)
                    || e.english_name.to_lowercase().contains(&q)
                    || e.name.to_lowercase().contains(&q)
                    || e.language.to_lowercase().contains(&q)
            })
            .take(50)
            .cloned()
            .collect()
    });

    let grouped = GROUPED_EDITIONS.read();
    let favorites = FAVORITE_EDITIONS.read();
    let downloaded = DOWNLOADED_EDITIONS.read();
    let all_text = text_editions.read();

    let downloaded_favs: Vec<Edition> = all_text
        .iter()
        .filter(|e| downloaded.contains(&e.identifier) && favorites.contains(&e.identifier))
        .cloned()
        .collect();
    let downloaded_only: Vec<Edition> = all_text
        .iter()
        .filter(|e| downloaded.contains(&e.identifier) && !favorites.contains(&e.identifier))
        .cloned()
        .collect();
    let fav_not_downloaded: Vec<Edition> = all_text
        .iter()
        .filter(|e| !downloaded.contains(&e.identifier) && favorites.contains(&e.identifier))
        .cloned()
        .collect();
    let recommended: Vec<Edition> = all_text
        .iter()
        .filter(|e| RECOMMENDED_TRANSLATIONS.contains(&e.identifier.as_str()))
        .cloned()
        .collect();

    let has_search = search.read().trim().len() >= 2;
    let search_list = search_results.read();

    rsx! {
        Modal {
            open: open,
            anchor: ModalAnchor::Top,
            size: ModalSize::Xl,
            class: "bg-background rounded-xl flex flex-col max-h-[85vh]".to_string(),
            on_close: Some(EventHandler::new(move |_| {
                show.set(false);
            })),
            div { class: "flex items-center gap-3 p-4 border-b border-border",
                button {
                    r#type: "button",
                    class: "p-2 hover:bg-muted rounded-lg transition cursor-pointer",
                    aria_label: "Close edition picker",
                    onclick: move |_| show.set(false),
                    XIcon { class: "w-5 h-5".to_string() }
                }
                DialogTitle { class: "text-lg font-semibold", "Choose Quran Edition" }
            }

            div { class: "px-4 pt-3",
                div { class: "relative",
                    input {
                        r#type: "text",
                        placeholder: "Search by translator, language, or ID...",
                        class: "w-full px-4 py-2.5 pl-10 border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-primary bg-background text-sm",
                        value: "{search}",
                        oninput: move |evt| search.set(evt.value()),
                    }
                    span { class: "absolute left-3 top-1/2 -translate-y-1/2 text-muted-foreground pointer-events-none",
                        SearchIcon { class: "w-4 h-4".to_string() }
                    }
                }
            }

            div { class: "flex-1 overflow-y-auto scrollbar-hide p-4 space-y-4",
                if has_search {
                    if search_list.is_empty() {
                        div { class: "text-center py-8",
                            p { class: "text-muted-foreground", "No editions found" }
                        }
                    } else {
                        div { class: "space-y-1",
                            p { class: "text-xs font-medium text-muted-foreground uppercase tracking-wide mb-2",
                                "{search_list.len()} results"
                            }
                            for edition in search_list.iter() {
                                EditionRow {
                                    key: "{edition.identifier}",
                                    edition: edition.clone(),
                                    active_compare,
                                    on_select,
                                }
                            }
                        }
                    }
                } else {
                    if !downloaded_favs.is_empty() || !downloaded_only.is_empty() {
                        {
                            let dl_count = downloaded_favs.len() + downloaded_only.len();
                            rsx! {
                                div { class: "space-y-2",
                                    p { class: "text-xs font-medium text-muted-foreground uppercase tracking-wide",
                                        "Downloaded ({dl_count})"
                                    }
                                    div { class: "space-y-1",
                                        for edition in downloaded_favs.iter() {
                                            EditionRow {
                                                key: "dlf-{edition.identifier}",
                                                edition: edition.clone(),
                                                active_compare,
                                                on_select,
                                            }
                                        }
                                        for edition in downloaded_only.iter() {
                                            EditionRow {
                                                key: "dlo-{edition.identifier}",
                                                edition: edition.clone(),
                                                active_compare,
                                                on_select,
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    if !fav_not_downloaded.is_empty() {
                        div { class: "space-y-2",
                            p { class: "text-xs font-medium text-muted-foreground uppercase tracking-wide inline-flex items-center gap-1",
                                StarFilledIcon { class: "w-3.5 h-3.5 text-amber-500".to_string() }
                                "Favorites ({fav_not_downloaded.len()})"
                            }
                            div { class: "space-y-1",
                                for edition in fav_not_downloaded.iter() {
                                    EditionRow {
                                        key: "fav-{edition.identifier}",
                                        edition: edition.clone(),
                                        active_compare,
                                        on_select,
                                    }
                                }
                            }
                        }
                    }

                    if !recommended.is_empty() {
                        div { class: "space-y-2",
                            p { class: "text-xs font-medium text-muted-foreground uppercase tracking-wide",
                                "Recommended"
                            }
                            div { class: "flex flex-wrap gap-2",
                                for edition in recommended.iter() {
                                    {
                                        let id = edition.identifier.clone();
                                        let is_fav = is_favorite(&edition.identifier);
                                        let is_dl = is_offline_available(&edition.identifier);
                                        rsx! {
                                            button {
                                                key: "rec-{edition.identifier}",
                                                r#type: "button",
                                                class: "inline-flex items-center gap-1 px-3 py-2 rounded-lg text-sm font-medium transition bg-muted/50 hover:bg-muted text-foreground cursor-pointer",
                                                onclick: move |_| on_select.call(id.clone()),
                                                if is_dl {
                                                    CheckIcon { class: "w-3.5 h-3.5 text-emerald-500".to_string() }
                                                }
                                                if is_fav {
                                                    StarFilledIcon { class: "w-3.5 h-3.5 text-amber-500".to_string() }
                                                }
                                                "{edition.english_name}"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    div { class: "space-y-2",
                        for (lang, editions) in grouped.iter() {
                            {
                                let lang_key = lang.clone();
                                let lang_key_for_toggle = lang.clone();
                                let is_expanded = expanded_languages.read().contains(&lang_key);
                                let count = editions.len();
                                let is_english = lang == "English";
                                rsx! {
                                    div { key: "{lang_key}",
                                        button {
                                            r#type: "button",
                                            class: "flex items-center justify-between w-full px-2 py-2 hover:bg-muted rounded-lg transition text-left cursor-pointer",
                                            onclick: move |_| {
                                                let mut expanded = expanded_languages.write();
                                                if let Some(pos) = expanded.iter().position(|l| l == &lang_key_for_toggle) {
                                                    expanded.remove(pos);
                                                } else {
                                                    expanded.push(lang_key_for_toggle.clone());
                                                }
                                            },
                                            div { class: "flex items-center gap-2",
                                                span { class: "text-muted-foreground inline-flex items-center",
                                                    if is_expanded || is_english {
                                                        ChevronDownIcon { class: "w-3.5 h-3.5".to_string() }
                                                    } else {
                                                        ChevronRightIcon { class: "w-3.5 h-3.5".to_string() }
                                                    }
                                                }
                                                span { class: "text-sm font-medium", "{lang}" }
                                            }
                                            span { class: "text-xs text-muted-foreground bg-muted px-2 py-0.5 rounded-full tabular-nums",
                                                "{count}"
                                            }
                                        }
                                        if is_expanded || is_english {
                                            div { class: "ml-4 space-y-1 mt-1",
                                                for edition in editions {
                                                    EditionRow {
                                                        key: "grp-{edition.identifier}",
                                                        edition: edition.clone(),
                                                        active_compare,
                                                        on_select,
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
    }
}

#[component]
fn EditionRow(
    edition: Edition,
    active_compare: SetCompare<String>,
    on_select: EventHandler<String>,
) -> Element {
    let is_active = use_set_compare_equal(edition.identifier.clone(), active_compare);
    let id = edition.identifier.clone();
    let id_for_star = edition.identifier.clone();
    let id_for_dl = edition.identifier.clone();
    let id_for_remove = edition.identifier.clone();
    let is_fav = is_favorite(&edition.identifier);
    let is_dl = is_offline_available(&edition.identifier);
    let downloading = *DOWNLOAD_IN_PROGRESS.read() == Some(edition.identifier.clone());
    let is_rtl = edition.direction.as_deref() == Some("rtl");
    let row_cls = if *is_active.read() {
        "flex items-center justify-between px-3 py-2 bg-emerald-500/10 border border-emerald-500/30 rounded-lg transition group"
    } else {
        "flex items-center justify-between px-3 py-2 hover:bg-accent/50 rounded-lg transition group"
    };

    rsx! {
        div { class: "{row_cls}",
            div {
                class: "flex-1 min-w-0 cursor-pointer",
                onclick: move |_| on_select.call(id.clone()),
                div { class: "flex items-center gap-2 flex-wrap",
                    span { class: "text-sm font-medium", "{edition.english_name}" }
                    if is_rtl {
                        span { class: "text-[10px] px-1.5 py-0.5 bg-muted rounded text-muted-foreground font-medium", "RTL" }
                    }
                    if *is_active.read() {
                        span { class: "text-[10px] px-1.5 py-0.5 bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 rounded font-medium", "Active" }
                    }
                }
                p { class: "text-xs text-muted-foreground truncate",
                    "{edition.name} · {edition.identifier}"
                }
            }
            div { class: "flex items-center gap-0.5 shrink-0",
                if downloading {
                    div { class: "p-1.5",
                        div { class: "w-4 h-4 border-2 border-muted-foreground border-t-transparent rounded-full animate-spin" }
                    }
                } else if is_dl {
                    button {
                        r#type: "button",
                        class: "p-1.5 hover:bg-muted rounded transition text-emerald-500 cursor-pointer",
                        title: "Downloaded — click to remove",
                        onclick: move |_| {
                            let id = id_for_remove.clone();
                            spawn(async move {
                                let _ = remove_offline_edition(&id).await;
                            });
                        },
                        CheckIcon { class: "w-4 h-4".to_string() }
                    }
                } else {
                    button {
                        r#type: "button",
                        class: "p-1.5 hover:bg-muted rounded transition text-muted-foreground opacity-0 group-hover:opacity-100 cursor-pointer",
                        title: "Download for offline",
                        onclick: move |_| {
                            let id = id_for_dl.clone();
                            spawn(async move {
                                let _ = download_edition(&id).await;
                            });
                        },
                        DownloadIcon { class: "w-4 h-4".to_string() }
                    }
                }
                button {
                    r#type: "button",
                    class: "p-1.5 hover:bg-muted rounded transition text-muted-foreground cursor-pointer",
                    onclick: move |_| toggle_favorite(&id_for_star),
                    if is_fav {
                        StarFilledIcon { class: "w-4 h-4 text-amber-500".to_string() }
                    } else {
                        StarIcon { class: "w-4 h-4 opacity-0 group-hover:opacity-100 transition-opacity".to_string() }
                    }
                }
            }
        }
    }
}
