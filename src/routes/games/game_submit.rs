//! `/games/submit` — Publish a Gamestr-compatible NIP-89 (`kind 31990`) Game Listing.
//!
//! Developers can submit a web game URL and/or link a NIP-5A/5D nsite `naddr` so
//! players get 1-click **"Play in App"** + **"Pin to Fast Pass"**, pick cover/icon
//! media directly from their Blossom library, select genres, and declare Gamestr
//! (`30762`) / NIP-133 (`33334`) high-score support.

use std::time::Duration;

use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use nostr_sdk::prelude::{EventBuilder, Kind};
use nostrblue_protocol::games::{
    build_game_listing_event_parts, GAME_GENRES, KIND_GAME_LISTING,
};

use crate::components::blossom_library_picker::BlossomLibraryPicker;
use crate::components::icons::{ArrowLeftIcon, GamepadIcon, PlusIcon, SparklesIcon};
use crate::routes::Route;
use crate::stores::games::fetch_games_catalog;
use crate::stores::nostr_client::HAS_SIGNER;
use crate::stores::publish_queue::enqueue_builder_to_relays_and_outbox;
use crate::stores::publish_queue::types::QueueEventType;
use crate::stores::relay::specialty::urls::GAMES_GAMESTR;

fn slugify(input: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in input.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    out.trim_matches('-').to_string()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PickerTarget {
    Icon,
    Banner,
}

#[component]
pub fn GameSubmit() -> Element {
    let nav = navigator();
    let toast = consume_toast();
    let has_signer = *HAS_SIGNER.read();

    let mut name = use_signal(String::new);
    let mut slug = use_signal(String::new);
    let mut slug_edited = use_signal(|| false);
    let mut about = use_signal(String::new);
    let mut play_url = use_signal(String::new);
    let mut nsite_address = use_signal(String::new);
    let mut icon_url = use_signal(String::new);
    let mut banner_url = use_signal(String::new);
    let mut selected_genres = use_signal(|| vec!["Arcade".to_string()]);
    let mut supports_gamestr = use_signal(|| true);
    let mut supports_nip133 = use_signal(|| false);
    let mut picker_open = use_signal(|| None::<PickerTarget>);
    let mut publishing = use_signal(|| false);
    let mut error_msg = use_signal(|| None::<String>);

    let handle_submit = move |e: FormEvent| {
        e.prevent_default();
        let name_val = name.read().trim().to_string();
        let slug_val = {
            let s = slug.read().trim().to_string();
            if s.is_empty() {
                slugify(&name_val)
            } else {
                s
            }
        };
        let play_val = play_url.read().trim().to_string();
        let nsite_val = nsite_address.read().trim().to_string();

        if name_val.is_empty() {
            error_msg.set(Some("Please enter a game title.".to_string()));
            return;
        }
        if slug_val.is_empty() {
            error_msg.set(Some("Please provide a valid URL slug identifier.".to_string()));
            return;
        }
        if play_val.is_empty() && nsite_val.is_empty() {
            error_msg.set(Some(
                "Provide either a Play HTTPS URL or a NIP-5A/5D nsite address.".to_string(),
            ));
            return;
        }

        let about_val = about.read().trim().to_string();
        let icon_val = icon_url.read().trim().to_string();
        let banner_val = banner_url.read().trim().to_string();
        let genres = selected_genres.read().clone();
        let gamestr = *supports_gamestr.read();
        let nip133 = *supports_nip133.read();

        error_msg.set(None);
        publishing.set(true);

        spawn(async move {
            let (content, tags) = build_game_listing_event_parts(
                &slug_val,
                &name_val,
                &about_val,
                (!icon_val.is_empty()).then_some(icon_val.as_str()),
                (!banner_val.is_empty()).then_some(banner_val.as_str()),
                (!play_val.is_empty()).then_some(play_val.as_str()),
                (!nsite_val.is_empty()).then_some(nsite_val.as_str()),
                &genres,
                gamestr,
                nip133,
            );
            let builder = EventBuilder::new(Kind::Custom(KIND_GAME_LISTING), content).tags(tags);
            match enqueue_builder_to_relays_and_outbox(
                builder,
                QueueEventType::Other("GameListing".to_string()),
                &[GAMES_GAMESTR.to_string()],
            )
            .await
            {
                Ok(_) => {
                    toast.success(
                        format!("Published {name_val} to the Nostr Games Directory!"),
                        ToastOptions::new().duration(Duration::from_secs(3)),
                    );
                    let _ = fetch_games_catalog().await;
                    let _ = nav.push(Route::GamesHub {});
                }
                Err(err) => {
                    error_msg.set(Some(format!("Publish failed: {err}")));
                }
            }
            publishing.set(false);
        });
    };

    rsx! {
        div { class: "min-h-screen bg-background pb-24 lg:pb-12",
            header { class: "sticky top-0 z-30 h-[52px] bg-background/85 backdrop-blur-md border-b border-border/60",
                div { class: "max-w-3xl mx-auto h-full px-3 sm:px-4 flex items-center gap-2.5",
                    Link {
                        to: Route::GamesHub {},
                        class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition shrink-0",
                        ArrowLeftIcon { class: "w-4 h-4".to_string() }
                    }
                    GamepadIcon { class: "w-4 h-4 text-violet-500 shrink-0".to_string() }
                    h1 { class: "text-sm sm:text-base font-bold text-foreground truncate",
                        "Submit Game to Directory"
                    }
                }
            }

            main { class: "max-w-3xl mx-auto px-3 sm:px-4 pt-6",
                if !has_signer {
                    div { class: "rounded-2xl border border-border bg-card p-6 text-center space-y-2",
                        p { class: "text-sm font-semibold text-foreground", "Sign in required" }
                        p { class: "text-xs text-muted-foreground",
                            "Connect a Nostr signer to publish a NIP-89 (kind 31990) game listing."
                        }
                    }
                } else {
                    form {
                        onsubmit: handle_submit,
                        class: "rounded-2xl border border-border bg-card p-5 sm:p-6 space-y-5",

                        if let Some(ref err) = *error_msg.read() {
                            div { class: "p-3 rounded-xl border border-destructive/40 bg-destructive/10 text-xs text-destructive",
                                "{err}"
                            }
                        }

                        div { class: "grid grid-cols-1 sm:grid-cols-2 gap-4",
                            label { class: "block space-y-1.5",
                                span { class: "text-xs font-semibold text-foreground", "Game Title *" }
                                input {
                                    r#type: "text",
                                    required: true,
                                    value: "{name}",
                                    oninput: move |e| {
                                        let v = e.value();
                                        if !*slug_edited.peek() {
                                            slug.set(slugify(&v));
                                        }
                                        name.set(v);
                                    },
                                    placeholder: "Space Blaster",
                                    class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-sm text-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                }
                            }
                            label { class: "block space-y-1.5",
                                span { class: "text-xs font-semibold text-foreground", "Identifier (`d`-tag slug) *" }
                                input {
                                    r#type: "text",
                                    required: true,
                                    value: "{slug}",
                                    oninput: move |e| {
                                        slug_edited.set(true);
                                        slug.set(e.value());
                                    },
                                    placeholder: "space-blaster",
                                    class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-sm font-mono text-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                }
                            }
                        }

                        label { class: "block space-y-1.5",
                            span { class: "text-xs font-semibold text-foreground", "Description" }
                            textarea {
                                rows: 3,
                                value: "{about}",
                                oninput: move |e| about.set(e.value()),
                                placeholder: "Describe gameplay, controls, and Nostr high-score integration...",
                                class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-sm text-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                            }
                        }

                        // Launch targets
                        div { class: "grid grid-cols-1 sm:grid-cols-2 gap-4",
                            label { class: "block space-y-1.5",
                                span { class: "text-xs font-semibold text-foreground", "Web Play URL (HTTPS)" }
                                input {
                                    r#type: "url",
                                    value: "{play_url}",
                                    oninput: move |e| play_url.set(e.value()),
                                    placeholder: "https://mygame.example/play",
                                    class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-sm text-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                }
                            }
                            div { class: "space-y-1.5",
                                div { class: "flex items-center justify-between",
                                    span { class: "text-xs font-semibold text-foreground inline-flex items-center gap-1",
                                        SparklesIcon { class: "w-3.5 h-3.5 text-cyan-500".to_string() }
                                        "NIP-5A/5D Nsite Address"
                                    }
                                    Link {
                                        to: Route::SiteNew {},
                                        class: "text-[11px] text-primary hover:underline",
                                        "Publish napplet"
                                    }
                                }
                                input {
                                    r#type: "text",
                                    value: "{nsite_address}",
                                    oninput: move |e| nsite_address.set(e.value()),
                                    placeholder: "naddr1... or 35129:<pubkey>:<d>",
                                    class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-sm font-mono text-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                }
                            }
                        }

                        // Media URLs + Blossom Library Picker
                        div { class: "grid grid-cols-1 sm:grid-cols-2 gap-4",
                            div { class: "space-y-1.5",
                                div { class: "flex items-center justify-between",
                                    span { class: "text-xs font-semibold text-foreground", "Cover Banner URL" }
                                    button {
                                        r#type: "button",
                                        class: "text-[11px] text-primary hover:underline cursor-pointer",
                                        onclick: move |_| {
                                            let next = if *picker_open.peek() == Some(PickerTarget::Banner) {
                                                None
                                            } else {
                                                Some(PickerTarget::Banner)
                                            };
                                            picker_open.set(next);
                                        },
                                        "Pick from Blossom"
                                    }
                                }
                                input {
                                    r#type: "url",
                                    value: "{banner_url}",
                                    oninput: move |e| banner_url.set(e.value()),
                                    placeholder: "https://...",
                                    class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-sm text-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                }
                            }
                            div { class: "space-y-1.5",
                                div { class: "flex items-center justify-between",
                                    span { class: "text-xs font-semibold text-foreground", "Icon / Avatar URL" }
                                    button {
                                        r#type: "button",
                                        class: "text-[11px] text-primary hover:underline cursor-pointer",
                                        onclick: move |_| {
                                            let next = if *picker_open.peek() == Some(PickerTarget::Icon) {
                                                None
                                            } else {
                                                Some(PickerTarget::Icon)
                                            };
                                            picker_open.set(next);
                                        },
                                        "Pick from Blossom"
                                    }
                                }
                                input {
                                    r#type: "url",
                                    value: "{icon_url}",
                                    oninput: move |e| icon_url.set(e.value()),
                                    placeholder: "https://...",
                                    class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-sm text-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                }
                            }
                        }

                        if let Some(target) = *picker_open.read() {
                            div { class: "rounded-xl border border-border bg-background/70 p-3 space-y-2",
                                div { class: "flex items-center justify-between",
                                    span { class: "text-xs font-semibold text-foreground",
                                        match target {
                                            PickerTarget::Banner => "Select Cover Banner from Blossom",
                                            PickerTarget::Icon => "Select Icon from Blossom",
                                        }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "text-xs text-muted-foreground hover:text-foreground cursor-pointer",
                                        onclick: move |_| picker_open.set(None),
                                        "Close"
                                    }
                                }
                                BlossomLibraryPicker {
                                    accept: "image/*",
                                    on_select: move |url: String| {
                                        match target {
                                            PickerTarget::Banner => banner_url.set(url),
                                            PickerTarget::Icon => icon_url.set(url),
                                        }
                                        picker_open.set(None);
                                    },
                                }
                            }
                        }

                        // Genres multi-select
                        div { class: "space-y-2",
                            span { class: "text-xs font-semibold text-foreground", "Genres" }
                            div { class: "flex flex-wrap gap-1.5",
                                for g in GAME_GENRES {
                                    {
                                        let g_str = (*g).to_string();
                                        let is_selected = selected_genres
                                            .read()
                                            .iter()
                                            .any(|x| x.eq_ignore_ascii_case(g));
                                        rsx! {
                                            button {
                                                key: "sub-genre-{g}",
                                                r#type: "button",
                                                class: if is_selected {
                                                    "px-3 py-1 rounded-full text-xs font-semibold bg-primary text-primary-foreground cursor-pointer transition"
                                                } else {
                                                    "px-3 py-1 rounded-full text-xs font-medium bg-muted text-muted-foreground hover:text-foreground cursor-pointer transition"
                                                },
                                                onclick: move |_| {
                                                    let mut list = selected_genres.peek().clone();
                                                    if let Some(idx) = list.iter().position(|x| x.eq_ignore_ascii_case(&g_str)) {
                                                        list.remove(idx);
                                                    } else {
                                                        list.push(g_str.clone());
                                                    }
                                                    selected_genres.set(list);
                                                },
                                                "{g}"
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        // High-score protocol support
                        div { class: "space-y-2 pt-1",
                            span { class: "text-xs font-semibold text-foreground", "High-Score & Leaderboard Protocol Support" }
                            div { class: "flex flex-wrap gap-4",
                                label { class: "inline-flex items-center gap-2 text-xs text-foreground cursor-pointer",
                                    input {
                                        r#type: "checkbox",
                                        checked: *supports_gamestr.read(),
                                        onchange: move |e| supports_gamestr.set(e.checked()),
                                        class: "rounded border-border",
                                    }
                                    "Gamestr Scores (kind 30762)"
                                }
                                label { class: "inline-flex items-center gap-2 text-xs text-foreground cursor-pointer",
                                    input {
                                        r#type: "checkbox",
                                        checked: *supports_nip133.read(),
                                        onchange: move |e| supports_nip133.set(e.checked()),
                                        class: "rounded border-border",
                                    }
                                    "NIP-133 Scores (kind 33334)"
                                }
                            }
                        }

                        div { class: "pt-2 flex items-center justify-end gap-2",
                            Link {
                                to: Route::GamesHub {},
                                class: "px-4 py-2 rounded-xl border border-border text-xs font-medium text-muted-foreground hover:text-foreground transition",
                                "Cancel"
                            }
                            button {
                                r#type: "submit",
                                disabled: *publishing.read(),
                                class: "inline-flex items-center gap-1.5 px-5 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 disabled:opacity-50 transition cursor-pointer",
                                PlusIcon { class: "w-3.5 h-3.5".to_string() }
                                if *publishing.read() { "Publishing..." } else { "Publish Game Listing" }
                            }
                        }
                    }
                }
            }
        }
    }
}
