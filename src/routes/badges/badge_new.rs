//! Badge Creation & Edit Studio (`BadgeNew`, NIP-58 Kind 30009).
//!
//! Supports optional `?edit=<naddr>` to update an existing badge definition
//! (locking `badge_id` read-only so the addressable coordinate stays intact),
//! Blossom uploads for both artwork & thumbnail, optional `WxH` dimensions,
//! and direct redirect to `Route::BadgeDetail` on publish so creators can
//! immediately award the badge.
use crate::components::composer::{ComposerCard, ComposerField, ComposerShell, ComposerWidth};
use crate::components::icons::AwardIcon;
use crate::components::MediaUploader;
use crate::hooks::{calculate_multi_hash, use_stale_guard, use_unsaved_changes};
use crate::routes::Route;
use crate::stores::create_menu_store::CreateAction;
use crate::stores::nostr_client;
use crate::utils::nip58;
use crate::utils::slugify;
use crate::utils::validation::is_valid_http_url;
use dioxus::prelude::*;

#[component]
pub fn BadgeNew(#[props(default)] edit: Option<String>) -> Element {
    let navigator = use_navigator();
    let is_editing = edit.as_deref().is_some_and(|s| !s.trim().is_empty());

    let mut badge_id = use_signal(String::new);
    let mut name = use_signal(String::new);
    let mut description = use_signal(String::new);
    let mut image_url = use_signal(String::new);
    let mut image_dims = use_signal(|| "512x512".to_string());
    let mut thumb_url = use_signal(String::new);
    let mut thumb_dims = use_signal(|| "64x64".to_string());
    let mut auto_id = use_signal(move || !is_editing);
    let mut loading_edit = use_signal(move || is_editing);
    let mut publishing = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let edit_guard = use_stale_guard();

    // Load existing badge when `?edit=<naddr>` is provided.
    use_effect(use_reactive(&edit, move |edit_opt| {
        let Some(addr) = edit_opt.filter(|s| !s.trim().is_empty()) else {
            loading_edit.set(false);
            return;
        };
        if !*nostr_client::CLIENT_INITIALIZED.read() {
            return;
        }
        let stamp = edit_guard.bump();
        loading_edit.set(true);
        spawn(async move {
            match nip58::fetch_badge_definition(&addr).await {
                Ok(existing) => {
                    if edit_guard.is_stale(stamp) {
                        return;
                    }
                    auto_id.set(false);
                    badge_id.set(existing.id);
                    name.set(existing.name.unwrap_or_default());
                    description.set(existing.description.unwrap_or_default());
                    image_url.set(existing.image.unwrap_or_default());
                    if let Some(d) = existing.image_dimensions {
                        image_dims.set(d);
                    }
                    thumb_url.set(existing.thumb.unwrap_or_default());
                    if let Some(d) = existing.thumb_dimensions {
                        thumb_dims.set(d);
                    }
                }
                Err(e) => {
                    if !edit_guard.is_stale(stamp) {
                        error.set(Some(format!("Could not load badge for editing: {e}")));
                    }
                }
            }
            if !edit_guard.is_stale(stamp) {
                loading_edit.set(false);
            }
        });
    }));

    let content_hash = use_memo(move || {
        calculate_multi_hash(&[
            &badge_id.read(),
            &name.read(),
            &description.read(),
            &image_url.read(),
            &thumb_url.read(),
        ])
    });
    let unsaved = use_unsaved_changes(content_hash);

    use_effect(move || {
        if !is_editing && *auto_id.read() && !name.read().is_empty() {
            badge_id.set(slugify(&name.read()));
        }
    });

    let handle_submit = use_callback(move |_: ()| {
        if *publishing.peek() {
            return;
        }
        publishing.set(true);
        error.set(None);
        let id = badge_id.read().trim().to_string();
        let n = {
            let s = name.read().trim().to_string();
            (!s.is_empty()).then_some(s)
        };
        let d = {
            let s = description.read().trim().to_string();
            (!s.is_empty()).then_some(s)
        };
        let img = {
            let s = image_url.read().trim().to_string();
            (!s.is_empty()).then_some(s)
        };
        let img_d = {
            let s = image_dims.read().trim().to_string();
            (!s.is_empty() && img.is_some()).then_some(s)
        };
        let thumb = {
            let s = thumb_url.read().trim().to_string();
            (!s.is_empty()).then_some(s)
        };
        let thumb_d = {
            let s = thumb_dims.read().trim().to_string();
            (!s.is_empty() && thumb.is_some()).then_some(s)
        };

        spawn(async move {
            match nip58::create_badge_definition(
                &id,
                n.as_deref(),
                d.as_deref(),
                img.as_deref(),
                img_d.as_deref(),
                thumb.as_deref(),
                thumb_d.as_deref(),
            )
            .await
            {
                Ok(_) => {
                    unsaved.mark_saved(*content_hash.peek());
                    // Redirect directly to the badge's detail page so the creator can award it right away.
                    if let Ok(pk) = nostr_client::get_cached_pubkey()
                        && let Some(naddr) = nip58::build_badge_naddr(&pk.to_hex(), &id)
                    {
                        navigator.push(Route::BadgeDetail { naddr });
                    } else {
                        navigator.push(Route::BadgesHome {});
                    }
                }
                Err(e) => {
                    error.set(Some(e));
                }
            }
            publishing.set(false);
        });
    });

    let can_publish =
        !badge_id.read().trim().is_empty() && !*publishing.read() && !*loading_edit.read();
    let preview_img = {
        let img = image_url.read().trim().to_string();
        let th = thumb_url.read().trim().to_string();
        if is_valid_http_url(&img) {
            Some(img)
        } else if is_valid_http_url(&th) {
            Some(th)
        } else {
            None
        }
    };

    rsx! {
        ComposerShell {
            action: Some(CreateAction::Badge),
            title: if is_editing { "Edit Badge".to_string() } else { "Create Badge".to_string() },
            subtitle: Some("NIP-58 Kind 30009 · Profile achievement badge".to_string()),
            width: ComposerWidth::Standard,
            back_route: Some(Route::BadgesHome {}),
            submit_label: if is_editing { "Update Badge".to_string() } else { "Publish Badge".to_string() },
            submitting_label: "Publishing…".to_string(),
            can_submit: can_publish,
            is_submitting: *publishing.read(),
            on_submit: handle_submit,
            error: error.read().clone(),
            on_dismiss_error: move |_| error.set(None),
            has_unsaved_changes: *unsaved.is_dirty.read(),

            // Live emblem pedestal preview
            div { class: "rounded-2xl bg-card border border-border overflow-hidden",
                div { class: "py-6 px-4 bg-gradient-to-br from-blue-500/12 via-muted/40 to-amber-500/10 flex flex-col items-center justify-center",
                    div { class: "w-28 h-28 rounded-2xl bg-card/90 border border-border/70 shadow-md flex items-center justify-center p-2.5",
                        if let Some(ref src) = preview_img {
                            img {
                                src: "{src}",
                                alt: "Badge preview",
                                class: "w-full h-full object-contain",
                            }
                        } else {
                            AwardIcon { class: "w-10 h-10 text-blue-500".to_string() }
                        }
                    }
                }
                div { class: "p-4 border-t border-border text-center",
                    h3 { class: "font-bold text-base text-foreground",
                        if name.read().trim().is_empty() { "Badge Name" } else { "{name}" }
                    }
                    if !description.read().trim().is_empty() {
                        p { class: "text-muted-foreground text-sm mt-1", "{description}" }
                    }
                    p { class: "text-xs text-muted-foreground mt-2 font-mono", "d: {badge_id}" }
                }
            }

            ComposerCard {
                title: Some("Badge Definition".to_string()),

                ComposerField { label: "Name".to_string(),
                    input {
                        class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                        r#type: "text",
                        placeholder: "Badge of Honor",
                        value: "{name}",
                        oninput: move |e| name.set(e.value()),
                    }
                }

                ComposerField {
                    label: "Badge ID".to_string(),
                    required: true,
                    helper: Some(if is_editing {
                        "Locked while editing so existing NIP-58 awards keep pointing to this badge.".to_string()
                    } else {
                        "Unique URL-safe identifier (cannot be changed after creation).".to_string()
                    }),
                    div { class: "flex gap-2",
                        input {
                            class: "flex-1 px-3.5 py-2.5 bg-background border border-border rounded-xl focus:outline-hidden focus:ring-2 focus:ring-blue-500/50 font-mono text-sm disabled:opacity-60",
                            r#type: "text",
                            placeholder: "badge-of-honor",
                            disabled: is_editing,
                            value: "{badge_id}",
                            oninput: move |e| {
                                badge_id.set(e.value());
                                auto_id.set(false);
                            },
                        }
                        if !is_editing {
                            button {
                                r#type: "button",
                                class: if *auto_id.read() {
                                    "px-3.5 py-2 rounded-xl bg-blue-500/15 text-blue-500 text-xs font-semibold transition cursor-pointer"
                                } else {
                                    "px-3.5 py-2 rounded-xl bg-muted hover:bg-accent text-muted-foreground text-xs font-medium transition cursor-pointer"
                                },
                                onclick: move |_| {
                                    let current = *auto_id.read();
                                    auto_id.set(!current);
                                    if !current {
                                        badge_id.set(slugify(&name.read()));
                                    }
                                },
                                "Auto"
                            }
                        }
                    }
                }

                ComposerField { label: "Description".to_string(),
                    textarea {
                        class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50 resize-y",
                        rows: "3",
                        placeholder: "Describe what this badge represents...",
                        value: "{description}",
                        oninput: move |e| description.set(e.value()),
                    }
                }
            }

            ComposerCard {
                title: Some("Badge Artwork".to_string()),
                description: Some("PNG, WebP, or SVG recommended. High-resolution emblem (512×512) and optional 64×64 thumbnail.".to_string()),

                ComposerField { label: "Artwork Image URL".to_string(),
                    div { class: "space-y-2.5",
                        div { class: "flex gap-2",
                            input {
                                class: "flex-1 px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                r#type: "url",
                                placeholder: "https://example.com/badge.png or upload below",
                                value: "{image_url}",
                                oninput: move |e| image_url.set(e.value()),
                            }
                            input {
                                class: "w-24 px-2.5 py-2.5 bg-background border border-border rounded-xl text-xs font-mono text-center focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                r#type: "text",
                                placeholder: "512x512",
                                title: "Image dimensions (WxH)",
                                value: "{image_dims}",
                                oninput: move |e| image_dims.set(e.value()),
                            }
                        }
                        MediaUploader {
                            accept: "image/*",
                            button_label: "Upload Artwork to Blossom".to_string(),
                            on_upload: move |url: String| image_url.set(url),
                        }
                    }
                }

                ComposerField { label: "Thumbnail URL (optional)".to_string(),
                    div { class: "space-y-2.5",
                        div { class: "flex gap-2",
                            input {
                                class: "flex-1 px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                r#type: "url",
                                placeholder: "https://example.com/badge-thumb.png",
                                value: "{thumb_url}",
                                oninput: move |e| thumb_url.set(e.value()),
                            }
                            input {
                                class: "w-24 px-2.5 py-2.5 bg-background border border-border rounded-xl text-xs font-mono text-center focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                r#type: "text",
                                placeholder: "64x64",
                                title: "Thumbnail dimensions (WxH)",
                                value: "{thumb_dims}",
                                oninput: move |e| thumb_dims.set(e.value()),
                            }
                        }
                        MediaUploader {
                            accept: "image/*",
                            button_label: "Upload Thumbnail to Blossom".to_string(),
                            on_upload: move |url: String| thumb_url.set(url),
                        }
                    }
                }
            }
        }
    }
}
