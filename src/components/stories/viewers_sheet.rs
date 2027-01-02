//! Bottom sheet displaying incoming opt-in `kind 1417` view receipts on the
//! signed-in user's own stories (`Sheet` from `crates/ui`).

use dioxus::prelude::*;
use nostrblue_ui::{Sheet, SheetContent, SheetSide};

use crate::components::icons::{CloseIcon, EyeIcon, InfoCircleIcon};
use crate::components::UserAvatar;
use crate::hooks::use_author_metadata;
use crate::routes::Route;
use crate::stores::stories_store::receipts::{viewers_for_story, StoryViewerEntry};
use crate::stores::ui::settings_store::SETTINGS;
use crate::utils::{format_relative_time_or, truncate_pubkey};

#[component]
pub fn StoryViewersSheet(
    story_id: String,
    open: bool,
    on_close: EventHandler<()>,
) -> Element {
    if !open {
        return rsx! {};
    }
    let viewers = viewers_for_story(&story_id);
    let own_receipts_on = SETTINGS.read().story_view_receipts;

    rsx! {
        Sheet {
            open: true,
            on_open_change: move |next: bool| {
                if !next {
                    on_close.call(());
                }
            },
            SheetContent {
                side: SheetSide::Bottom,
                class: "max-h-[72vh] rounded-t-2xl p-0 bg-background border-t border-border flex flex-col".to_string(),
                style: "gap: 0;",
                aria_label: "Story viewers",
                div { class: "flex items-center justify-between px-4 py-3 border-b border-border shrink-0",
                    div { class: "flex items-center gap-2",
                        EyeIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                        h3 { class: "text-base font-semibold",
                            if viewers.is_empty() {
                                "Viewers"
                            } else {
                                "Seen by {viewers.len()}"
                            }
                        }
                    }
                    button {
                        r#type: "button",
                        class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground cursor-pointer",
                        aria_label: "Close viewers",
                        onclick: move |_| on_close.call(()),
                        CloseIcon { class: "w-4 h-4".to_string() }
                    }
                }

                div { class: "flex-1 overflow-y-auto scrollbar-styled px-4 py-3 space-y-2",
                    if viewers.is_empty() {
                        div { class: "py-8 text-center space-y-2",
                            p { class: "text-sm font-medium text-foreground",
                                "No view receipts yet"
                            }
                            p { class: "text-xs text-muted-foreground max-w-xs mx-auto leading-relaxed",
                                "Viewers only appear here when they have opted in to sending story view receipts."
                            }
                        }
                    } else {
                        for entry in viewers.iter() {
                            StoryViewerRow {
                                key: "{entry.pubkey}",
                                entry: entry.clone(),
                                on_close,
                            }
                        }
                    }
                }

                div { class: "px-4 py-3 border-t border-border bg-muted/30 flex items-center gap-2 text-xs text-muted-foreground shrink-0",
                    InfoCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                    span {
                        if own_receipts_on {
                            "Your outgoing story view receipts are ON (Settings → Privacy)."
                        } else {
                            "Your outgoing story view receipts are OFF by default (Settings → Privacy)."
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn StoryViewerRow(entry: StoryViewerEntry, on_close: EventHandler<()>) -> Element {
    let nav = navigator();
    let meta = use_author_metadata(entry.pubkey.clone());
    let name = meta
        .read()
        .as_ref()
        .and_then(|m| m.display_name.clone().or_else(|| m.name.clone()))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| truncate_pubkey(&entry.pubkey));
    let picture = meta.read().as_ref().and_then(|m| m.picture.clone());
    let seen_ago = format_relative_time_or(entry.viewed_at, "just now");
    let pk_nav = entry.pubkey.clone();

    rsx! {
        button {
            r#type: "button",
            class: "w-full flex items-center justify-between gap-3 p-2 rounded-xl hover:bg-muted/60 transition text-left cursor-pointer",
            onclick: move |_| {
                on_close.call(());
                nav.push(Route::Profile { pubkey: pk_nav.clone() });
            },
            div { class: "flex items-center gap-2.5 min-w-0",
                UserAvatar {
                    picture,
                    name: name.clone(),
                    class: "w-9 h-9 rounded-full".to_string(),
                    author_pubkey: Some(entry.pubkey.clone()),
                }
                span { class: "text-sm font-medium truncate", "{name}" }
            }
            span { class: "text-xs text-muted-foreground shrink-0", "{seen_ago}" }
        }
    }
}
