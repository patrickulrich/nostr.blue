//! Custom Feed Creator & Manager modal wired into the Home feed switcher.
//!
//! Persists user-authored [`FeedDefinition`] entries into
//! `AppSettings.home_feed.custom_feeds` (synced across devices via encrypted
//! NIP-78 `UserPrefsBlob` and automatically cleared on logout).

mod editor;
pub mod helpers;

use crate::components::icons::{
    BookOpenIcon, CameraIcon, ChevronDownIcon, ChevronUpIcon, CpuIcon, PlusIcon, SparklesIcon,
    ZapIcon,
};
use crate::components::modal::{ModalAnchor, ModalSize};
use crate::components::Modal;
use crate::feeds::definition::FeedDefinition;
use crate::hooks::UserList;
use crate::stores::settings_store::{self, AppSettingsStoreExt, SETTINGS};
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use editor::CustomFeedEditor;
use helpers::{
    content_types_summary, duplicate_custom_feed, move_custom_feed, slugify_feed_id,
    starter_template, upsert_custom_feed,
};
use std::time::Duration;

#[derive(Clone, PartialEq)]
enum ManagerView {
    List,
    Edit { draft: FeedDefinition, is_new: bool },
}

/// Modal dialog for listing, reordering, pinning, creating, editing,
/// duplicating, previewing, and deleting Custom Feeds.
#[component]
pub fn CustomFeedManagerModal(
    open: Signal<bool>,
    all_lists: Signal<Vec<UserList>>,
    #[props(default = None)] active_custom_feed_id: Option<String>,
    #[props(default = None)] initial_edit_feed: Option<FeedDefinition>,
    on_open_feed: EventHandler<FeedDefinition>,
    #[props(default = None)] on_active_updated: Option<EventHandler<FeedDefinition>>,
    #[props(default = None)] on_active_deleted: Option<EventHandler<()>>,
    on_close: EventHandler<()>,
) -> Element {
    let toast = consume_toast();
    let mut view = use_signal(move || match initial_edit_feed {
        Some(draft) => ManagerView::Edit {
            draft,
            is_new: false,
        },
        None => ManagerView::List,
    });
    let mut saving = use_signal(|| false);

    let custom_feeds = SETTINGS.resolve().home_feed().read().custom_feeds.clone();

    let modal_title = match &*view.read() {
        ManagerView::List => "Custom Feeds".to_string(),
        ManagerView::Edit { is_new: true, .. } => "New Custom Feed".to_string(),
        ManagerView::Edit { is_new: false, .. } => "Edit Custom Feed".to_string(),
    };

    let mut start_new_feed = move |template: FeedDefinition| {
        view.set(ManagerView::Edit {
            draft: template,
            is_new: true,
        });
    };

    let active_id_for_save = active_custom_feed_id.clone();
    let handle_save = move |(mut feed, open_after): (FeedDefinition, bool)| {
        if *saving.peek() {
            return;
        }
        let active_id = active_id_for_save.clone();
        saving.set(true);
        spawn(async move {
            let now = crate::platform::timestamp::now_secs();
            if feed.id.is_empty() {
                let existing_ids: Vec<String> = SETTINGS
                    .resolve()
                    .home_feed()
                    .peek()
                    .custom_feeds
                    .iter()
                    .map(|f| f.id.clone())
                    .collect();
                feed.id = slugify_feed_id(&feed.name, &existing_ids, now);
            }
            let saved = feed.clone();
            settings_store::update_home_feed_settings(move |hf| {
                upsert_custom_feed(&mut hf.custom_feeds, feed);
            })
            .await;
            saving.set(false);
            toast.success(
                format!("Saved \"{}\"", saved.name),
                ToastOptions::new().duration(Duration::from_secs(3)),
            );
            if open_after {
                view.set(ManagerView::List);
                on_open_feed.call(saved);
            } else {
                if active_id.as_deref() == Some(saved.id.as_str())
                    && let Some(cb) = on_active_updated
                {
                    cb.call(saved);
                }
                view.set(ManagerView::List);
            }
        });
    };

    let active_id_for_delete = active_custom_feed_id.clone();

    rsx! {
        Modal {
            open,
            on_close: move |_| {
                view.set(ManagerView::List);
                on_close.call(());
            },
            title: Some(modal_title),
            size: Some(ModalSize::Xl),
            anchor: ModalAnchor::Top,
            div { class: "p-4 sm:p-5 space-y-4",
                match view.read().clone() {
                    ManagerView::List => rsx! {
                        div { class: "flex flex-wrap items-center justify-between gap-3",
                            p { class: "text-xs text-muted-foreground",
                                "Build custom feeds from follows, lists, interest sets, hashtags, relays, geohashes, or NIP-90 DVMs. Pinned feeds appear in your Home switcher."
                            }
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 text-xs font-semibold transition shrink-0",
                                onclick: move |_| start_new_feed(FeedDefinition::default()),
                                PlusIcon { class: "w-3.5 h-3.5".to_string() }
                                span { "New Custom Feed" }
                            }
                        }

                        // Quick starter templates
                        div { class: "flex flex-wrap items-center gap-2 text-xs",
                            span { class: "text-muted-foreground", "Quick start:" }
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full border border-border hover:bg-accent transition",
                                onclick: move |_| start_new_feed(starter_template("media")),
                                CameraIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                                span { "Media & Art" }
                            }
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full border border-border hover:bg-accent transition",
                                onclick: move |_| start_new_feed(starter_template("reads")),
                                BookOpenIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                                span { "Long-Form Reads" }
                            }
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full border border-border hover:bg-accent transition",
                                onclick: move |_| start_new_feed(starter_template("topic")),
                                ZapIcon { class: "w-3.5 h-3.5 text-amber-500".to_string() }
                                span { "Bitcoin & Nostr" }
                            }
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full border border-border hover:bg-accent transition",
                                onclick: move |_| start_new_feed(starter_template("dvm")),
                                CpuIcon { class: "w-3.5 h-3.5 text-primary".to_string() }
                                span { "Algorithmic DVM" }
                            }
                        }

                        if custom_feeds.is_empty() {
                            div { class: "text-center py-10 px-4 rounded-xl border border-dashed border-border space-y-2.5",
                                div { class: "w-11 h-11 mx-auto rounded-full nb-orb-surface flex items-center justify-center text-primary",
                                    SparklesIcon { class: "w-5 h-5".to_string() }
                                }
                                h4 { class: "font-semibold text-sm text-foreground", "No custom feeds yet" }
                                p { class: "text-xs text-muted-foreground max-w-md mx-auto",
                                    "Create a feed tailored to your favorite topics, people lists, media types, or dedicated relays — synced privately across your devices."
                                }
                            }
                        } else {
                            div { class: "space-y-2.5",
                                for (idx, feed) in custom_feeds.iter().enumerate() {
                                    {
                                        let total = custom_feeds.len();
                                        let is_active = active_custom_feed_id.as_deref() == Some(feed.id.as_str());
                                        let summary = feed.source_summary();
                                        let ct_summary = content_types_summary(&feed.content_types);
                                        let feed_for_open = feed.clone();
                                        let feed_for_edit = feed.clone();
                                        let feed_for_dup = feed.clone();
                                        let id_for_pin = feed.id.clone();
                                        let id_for_up = feed.id.clone();
                                        let id_for_down = feed.id.clone();
                                        let id_for_delete = feed.id.clone();
                                        let active_del = active_id_for_delete.clone();
                                        let pinned = feed.pinned_to_home;
                                        rsx! {
                                            div {
                                                key: "cf-{feed.id}",
                                                class: if is_active {
                                                    "p-3.5 rounded-xl border border-primary/50 bg-primary/5 space-y-2.5"
                                                } else {
                                                    "p-3.5 rounded-xl border border-border bg-card space-y-2.5"
                                                },
                                                div { class: "flex items-start justify-between gap-3",
                                                    div { class: "min-w-0 flex-1 space-y-0.5",
                                                        div { class: "flex items-center gap-2",
                                                            span { class: "text-lg shrink-0", "{feed.icon}" }
                                                            span { class: "font-semibold text-sm truncate", "{feed.name}" }
                                                            if pinned {
                                                                span { class: "px-1.5 py-0.5 rounded bg-primary/15 text-primary text-[10px] font-semibold shrink-0",
                                                                    "Pinned"
                                                                }
                                                            }
                                                            if is_active {
                                                                span { class: "px-1.5 py-0.5 rounded bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 text-[10px] font-semibold shrink-0",
                                                                    "Active"
                                                                }
                                                            }
                                                        }
                                                        p { class: "text-xs text-muted-foreground truncate", "{summary}" }
                                                        p { class: "text-[11px] text-muted-foreground/80 truncate",
                                                            "{ct_summary}"
                                                            if feed.include_replies { " · +Replies" }
                                                            if feed.wot_only { " · WoT" }
                                                        }
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        class: "px-3 py-1.5 rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 text-xs font-medium transition shrink-0",
                                                        onclick: move |_| on_open_feed.call(feed_for_open.clone()),
                                                        "Open"
                                                    }
                                                }
                                                div { class: "flex flex-wrap items-center gap-1.5 pt-2 border-t border-border/60 text-xs",
                                                    button {
                                                        r#type: "button",
                                                        class: "px-2.5 py-1 rounded-md border border-border hover:bg-accent transition",
                                                        onclick: move |_| {
                                                            let id = id_for_pin.clone();
                                                            spawn(async move {
                                                                settings_store::update_home_feed_settings(move |hf| {
                                                                    if let Some(f) = hf.custom_feeds.iter_mut().find(|f| f.id == id) {
                                                                        f.pinned_to_home = !f.pinned_to_home;
                                                                    }
                                                                })
                                                                .await;
                                                            });
                                                        },
                                                        if pinned { "Unpin" } else { "Pin to Home" }
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        class: "inline-flex items-center justify-center p-1.5 rounded-md border border-border hover:bg-accent transition disabled:opacity-40",
                                                        disabled: idx == 0,
                                                        title: "Move up",
                                                        aria_label: "Move feed up",
                                                        onclick: move |_| {
                                                            let id = id_for_up.clone();
                                                            spawn(async move {
                                                                settings_store::update_home_feed_settings(move |hf| {
                                                                    move_custom_feed(&mut hf.custom_feeds, &id, -1);
                                                                })
                                                                .await;
                                                            });
                                                        },
                                                        ChevronUpIcon { class: "w-3.5 h-3.5".to_string() }
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        class: "inline-flex items-center justify-center p-1.5 rounded-md border border-border hover:bg-accent transition disabled:opacity-40",
                                                        disabled: idx + 1 >= total,
                                                        title: "Move down",
                                                        aria_label: "Move feed down",
                                                        onclick: move |_| {
                                                            let id = id_for_down.clone();
                                                            spawn(async move {
                                                                settings_store::update_home_feed_settings(move |hf| {
                                                                    move_custom_feed(&mut hf.custom_feeds, &id, 1);
                                                                })
                                                                .await;
                                                            });
                                                        },
                                                        ChevronDownIcon { class: "w-3.5 h-3.5".to_string() }
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        class: "px-2.5 py-1 rounded-md border border-border hover:bg-accent transition",
                                                        onclick: move |_| {
                                                            view.set(ManagerView::Edit {
                                                                draft: feed_for_edit.clone(),
                                                                is_new: false,
                                                            });
                                                        },
                                                        "Edit"
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        class: "px-2.5 py-1 rounded-md border border-border hover:bg-accent transition",
                                                        onclick: move |_| {
                                                            let existing = SETTINGS.resolve().home_feed().peek().custom_feeds.clone();
                                                            let dup = duplicate_custom_feed(
                                                                &existing,
                                                                &feed_for_dup,
                                                                crate::platform::timestamp::now_secs(),
                                                            );
                                                            view.set(ManagerView::Edit {
                                                                draft: dup,
                                                                is_new: true,
                                                            });
                                                        },
                                                        "Duplicate"
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        class: "px-2.5 py-1 rounded-md text-destructive hover:bg-destructive/10 transition ml-auto",
                                                        onclick: move |_| {
                                                            let id = id_for_delete.clone();
                                                            let was_active = active_del.as_deref() == Some(id.as_str());
                                                            spawn(async move {
                                                                settings_store::update_home_feed_settings(move |hf| {
                                                                    hf.custom_feeds.retain(|f| f.id != id);
                                                                })
                                                                .await;
                                                                if was_active
                                                                    && let Some(cb) = on_active_deleted
                                                                {
                                                                    cb.call(());
                                                                }
                                                                toast.info(
                                                                    "Custom feed deleted".to_string(),
                                                                    ToastOptions::new().duration(Duration::from_secs(3)),
                                                                );
                                                            });
                                                        },
                                                        "Delete"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    },
                    ManagerView::Edit { draft, is_new } => rsx! {
                        for draft in std::iter::once(draft) {
                            CustomFeedEditor {
                                key: "{draft.id}-{is_new}",
                                initial: draft,
                                is_new,
                                all_lists,
                                saving: ReadSignal::from(saving),
                                on_cancel: move |_| view.set(ManagerView::List),
                                on_save: handle_save.clone(),
                            }
                        }
                    },
                }
            }
        }
    }
}
