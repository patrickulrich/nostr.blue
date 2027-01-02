//! Verse Social Sheet — slide-over panel showing community NIP-84 highlights,
//! followed friends' reflections, and the reader's own public + private notes
//! for a specific Bible verse or Quran ayah.
use crate::components::sheet::{SheetContent, SheetDescription, SheetHeader, SheetSide, SheetTitle};
use crate::components::{HighlightCard, Sheet};
use crate::stores::auth_store;
use crate::stores::faith_store::{self, PrivateHighlight};
use crate::utils::format_relative_time_or;
use crate::utils::nip84::Highlight;
use dioxus::prelude::*;
use nostrblue_core::stores::ui::i18n::tr;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::collections::HashSet;

#[component]
pub fn VerseSocialSheet(
    open: bool,
    reference: String,
    verse_text: String,
    chapter_key: String,
    verse_num: u32,
    public_highlights: Vec<Highlight>,
    followed_pubkeys: HashSet<String>,
    on_add_highlight: EventHandler<()>,
    on_close: EventHandler<()>,
) -> Element {
    let mut tab = use_signal(|| "community"); // "community" | "following" | "mine"
    let mut promoting_id = use_signal(|| Option::<String>::None);
    let my_pubkey = auth_store::get_pubkey().map(|s| s.to_ascii_lowercase());
    let toast = consume_toast();

    let private_notes: Vec<PrivateHighlight> = faith_store::private_highlights_for_chapter(&chapter_key)
        .into_iter()
        .filter(|h| h.verses.contains(&verse_num))
        .collect();

    let following_highlights: Vec<Highlight> = public_highlights
        .iter()
        .filter(|h| followed_pubkeys.contains(&h.pubkey.to_ascii_lowercase()))
        .cloned()
        .collect();

    let my_public_highlights: Vec<Highlight> = public_highlights
        .iter()
        .filter(|h| {
            my_pubkey
                .as_deref()
                .is_some_and(|pk| pk == h.pubkey.to_ascii_lowercase())
        })
        .cloned()
        .collect();

    let my_total = private_notes.len() + my_public_highlights.len();
    let active_tab = *tab.read();

    rsx! {
        Sheet {
            open,
            on_open_change: move |next: bool| {
                if !next {
                    on_close.call(());
                }
            },
            SheetContent {
                side: SheetSide::Right,
                class: "w-full sm:max-w-lg overflow-y-auto scrollbar-styled p-5 flex flex-col gap-4".to_string(),
                SheetHeader {
                    SheetTitle { "{reference}" }
                    SheetDescription {
                        "Community reflections, friends' highlights, and your personal notes on this verse."
                    }
                }

                // Verse quote callout + Add Highlight CTA
                div { class: "p-3.5 rounded-xl bg-muted/40 border border-border/70 space-y-3",
                    p { class: "font-serif text-sm leading-relaxed text-foreground",
                        "“{verse_text}”"
                    }
                    button {
                        r#type: "button",
                        class: "w-full py-2 px-3 rounded-lg bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 transition",
                        onclick: move |_| on_add_highlight.call(()),
                        "+ Highlight or Write Reflection"
                    }
                }

                // Tabs
                div { class: "flex gap-1.5 border-b border-border pb-2",
                    for (id, label, count) in [
                        ("community", "Community".to_string(), public_highlights.len()),
                        ("following", "Following".to_string(), following_highlights.len()),
                        ("mine", tr("faith.study_notes"), my_total),
                    ] {
                        button {
                            key: "{id}",
                            r#type: "button",
                            class: if active_tab == id {
                                "px-3 py-1.5 rounded-lg bg-primary/15 text-primary text-xs font-semibold transition"
                            } else {
                                "px-3 py-1.5 rounded-lg text-muted-foreground hover:bg-muted text-xs font-medium transition"
                            },
                            onclick: move |_| tab.set(id),
                            "{label} ({count})"
                        }
                    }
                }

                // Tab content
                div { class: "space-y-3 pb-8",
                    if active_tab == "community" {
                        if public_highlights.is_empty() {
                            div { class: "text-center py-10 text-muted-foreground space-y-1",
                                p { class: "text-sm font-medium", "No community reflections on this verse yet" }
                                p { class: "text-xs", "Be the first to share what stood out to you." }
                            }
                        } else {
                            for h in public_highlights.iter() {
                                HighlightCard {
                                    key: "{h.event.id}",
                                    event: h.event.clone(),
                                    compact_context: true,
                                }
                            }
                        }
                    } else if active_tab == "following" {
                        if following_highlights.is_empty() {
                            div { class: "text-center py-10 text-muted-foreground space-y-1",
                                p { class: "text-sm font-medium", "None of your follows have highlighted this verse yet" }
                                p { class: "text-xs", "Switch to Community to see reflections across Nostr." }
                            }
                        } else {
                            for h in following_highlights.iter() {
                                HighlightCard {
                                    key: "{h.event.id}",
                                    event: h.event.clone(),
                                    compact_context: true,
                                }
                            }
                        }
                    } else {
                        if private_notes.is_empty() && my_public_highlights.is_empty() {
                            div { class: "text-center py-10 text-muted-foreground space-y-1",
                                p { class: "text-sm font-medium", "You haven't highlighted this verse yet" }
                                p { class: "text-xs", "Save a private encrypted study note or publish publicly." }
                            }
                        } else {
                            for priv_h in private_notes.iter() {
                                {
                                    let pid = priv_h.id.clone();
                                    let pid_del = priv_h.id.clone();
                                    let item_for_promote = priv_h.clone();
                                    let is_promoting = promoting_id.read().as_deref() == Some(pid.as_str());
                                    let ts = format_relative_time_or(priv_h.updated_at, "Recently");
                                    rsx! {
                                        div {
                                            key: "{priv_h.id}",
                                            class: "p-3.5 rounded-xl bg-card border border-border border-l-4 {priv_h.color.border_class()} space-y-2",
                                            div { class: "flex items-center justify-between gap-2 text-xs",
                                                span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-muted font-medium text-foreground",
                                                    crate::components::icons::LockIcon { class: "w-3 h-3".to_string() }
                                                    "Private Note"
                                                }
                                                span { class: "text-muted-foreground", "{ts}" }
                                            }
                                            if let Some(ref note_text) = priv_h.note {
                                                p { class: "text-sm text-foreground leading-relaxed whitespace-pre-line",
                                                    "{note_text}"
                                                }
                                            } else {
                                                p { class: "text-xs italic text-muted-foreground",
                                                    "Highlighted in {priv_h.color.label()} (no note attached)"
                                                }
                                            }
                                            if !priv_h.tags.is_empty() {
                                                div { class: "flex flex-wrap gap-1",
                                                    for t in priv_h.tags.iter() {
                                                        span { key: "{t}", class: "px-2 py-0.5 rounded-full bg-muted text-[11px] text-muted-foreground", "#{t}" }
                                                    }
                                                }
                                            }
                                            div { class: "flex items-center gap-2 pt-2 border-t border-border/60",
                                                if auth_store::is_authenticated() {
                                                    button {
                                                        r#type: "button",
                                                        disabled: is_promoting,
                                                        class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-lg bg-primary/10 text-primary hover:bg-primary/20 text-xs font-medium transition disabled:opacity-50 cursor-pointer",
                                                        onclick: move |_| {
                                                            let item = item_for_promote.clone();
                                                            let id = item.id.clone();
                                                            promoting_id.set(Some(id));
                                                            spawn(async move {
                                                                match faith_store::promote_private_to_public(&item, false).await {
                                                                    Ok(_) => {
                                                                        toast.success(
                                                                            "Shared publicly as a NIP-84 highlight!".to_string(),
                                                                            ToastOptions::new(),
                                                                        );
                                                                    }
                                                                    Err(e) => {
                                                                        toast.error(
                                                                            format!("Failed to share: {e}"),
                                                                            ToastOptions::new(),
                                                                        );
                                                                    }
                                                                }
                                                                promoting_id.set(None);
                                                            });
                                                        },
                                                        if is_promoting {
                                                            "Sharing..."
                                                        } else {
                                                            crate::components::icons::GlobeIcon { class: "w-3.5 h-3.5".to_string() }
                                                            "Share to Nostr"
                                                        }
                                                    }
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: "px-2.5 py-1 rounded-lg text-destructive hover:bg-destructive/10 text-xs font-medium ml-auto transition",
                                                    onclick: move |_| {
                                                        let id = pid_del.clone();
                                                        spawn(async move {
                                                            let _ = faith_store::delete_private_highlight(&id).await;
                                                        });
                                                    },
                                                    "Delete"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            for h in my_public_highlights.iter() {
                                HighlightCard {
                                    key: "{h.event.id}",
                                    event: h.event.clone(),
                                    compact_context: true,
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
