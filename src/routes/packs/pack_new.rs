//! Pack Create/Edit Page
//!
//! Form for creating or editing starter packs (kind 39089).
//! Edit mode: reads `pack_edit_naddr` from localStorage.

use dioxus::prelude::*;
use nostr_sdk::prelude::*;

use crate::components::composer::{ComposerCard, ComposerField, ComposerShell, ComposerWidth};
use crate::components::icons::{ChevronDownIcon, ChevronUpIcon};
use crate::components::ArticleCoverUploader;
use crate::hooks::{calculate_multi_hash, use_unsaved_changes};
use crate::routes::Route;
use crate::stores::create_menu_store::CreateAction;
use crate::stores::packs_store::PackMember;
use crate::stores::{nostr_client, packs_store, profiles};
use crate::utils::truncate_pubkey;
use crate::utils::validation::is_valid_http_url;

/// Pack create/edit page
#[component]
#[allow(unused_mut, clippy::needless_return)]
pub fn PackNew() -> Element {
    let navigator = use_navigator();

    // Form state
    let mut name = use_signal(String::new);
    let mut description = use_signal(String::new);
    let mut image_url = use_signal(String::new);
    let mut members = use_signal(Vec::<PackMember>::new);
    let mut edit_d_tag = use_signal(|| None::<String>);
    let mut is_edit = use_signal(|| false);

    // Search state — the search cascade (instant cache scan, debounced relay
    // streaming, identifier short-circuits) runs in the shared typeahead hook.
    let mut search_query = use_signal(String::new);
    let search_enabled = use_signal(|| true);
    let search_participants = use_signal(Vec::<PublicKey>::new);
    let typeahead = crate::hooks::use_profile_typeahead::use_profile_typeahead(
        search_query,
        search_enabled,
        search_participants,
        crate::hooks::use_profile_typeahead::TypeaheadOptions::default(),
    );
    let search_results = typeahead.results();
    let searching = typeahead.is_searching();

    // UI state
    let mut publishing = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let mut loading_edit = use_signal(|| false);
    let mut show_remove_all_confirm = use_signal(|| false);

    let content_hash = use_memo(move || {
        let members_repr = members
            .read()
            .iter()
            .map(|m| {
                format!(
                    "{}\x1f{}",
                    m.pubkey,
                    m.relay_hint.as_deref().unwrap_or("")
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        calculate_multi_hash(&[
            &name.read(),
            &description.read(),
            &image_url.read(),
            &members_repr,
        ])
    });
    let unsaved = use_unsaved_changes(content_hash);

    // Check for edit mode via localStorage
    use_effect(move || {
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }

        {
            if let Some(naddr) = crate::platform::storage::get_string("pack_edit_naddr") {
                // Clear it immediately
                let _ = crate::platform::storage::delete("pack_edit_naddr");
                if !naddr.is_empty() {
                    is_edit.set(true);
                    loading_edit.set(true);
                    spawn(async move {
                        match packs_store::fetch_pack_by_naddr(&naddr).await {
                            Ok(Some(pack)) => {
                                name.set(pack.name.clone());
                                description
                                    .set(pack.description.clone().unwrap_or_default());
                                image_url.set(pack.image_url.clone().unwrap_or_default());
                                members.set(pack.members.clone());
                                edit_d_tag.set(Some(pack.d_tag.clone()));
                                unsaved.mark_saved(*content_hash.read());

                                // Prefetch member profiles
                                let pubkeys: Vec<String> =
                                    pack.members.iter().map(|m| m.pubkey.clone()).collect();
                                profiles::prefetch_profiles(pubkeys).await;
                            }
                            Ok(None) => {
                                error.set(Some("Pack not found for editing".to_string()));
                            }
                            Err(e) => {
                                error.set(Some(format!("Failed to load pack: {}", e)));
                            }
                        }
                        loading_edit.set(false);
                    });
                }
            }
        }
    });

    let can_publish = !*loading_edit.read()
        && !name.read().trim().is_empty()
        && !members.read().is_empty()
        && !*publishing.read();

    let handle_publish = use_callback(move |_: ()| {
        if *publishing.peek() || *loading_edit.peek() {
            return;
        }
        publishing.set(true);
        error.set(None);
        let n = name.read().clone();
        let d = if description.read().is_empty() {
            None
        } else {
            Some(description.read().clone())
        };
        let img = if image_url.read().is_empty() {
            None
        } else {
            Some(image_url.read().clone()).filter(|u| is_valid_http_url(u))
        };
        let m = members.read().clone();
        let d_tag = edit_d_tag.read().clone();
        spawn(async move {
            match packs_store::publish_starter_pack(
                &n,
                d.as_deref(),
                img.as_deref(),
                &m,
                d_tag.as_deref(),
            )
            .await
            {
                Ok(naddr) => {
                    log::info!("Pack published: {}", naddr);
                    unsaved.mark_saved(*content_hash.read());
                    navigator.push(Route::PackDetail { naddr });
                }
                Err(e) => {
                    log::error!("Failed to publish pack: {}", e);
                    error.set(Some(e));
                }
            }
            publishing.set(false);
        });
    });

    rsx! {
        ComposerShell {
            action: Some(CreateAction::Pack),
            title: if *is_edit.read() {
                "Edit Starter Pack".to_string()
            } else {
                "Create Starter Pack".to_string()
            },
            subtitle: Some("Kind 39089 · Curated Nostr follow pack".to_string()),
            width: ComposerWidth::Standard,
            back_route: Some(Route::PacksHome {}),
            submit_label: if *is_edit.read() {
                "Update Pack".to_string()
            } else {
                "Publish Pack".to_string()
            },
            submitting_label: "Publishing…".to_string(),
            can_submit: can_publish,
            is_submitting: *publishing.read(),
            on_submit: handle_publish,
            error: error.read().clone(),
            on_dismiss_error: move |_| error.set(None),
            has_unsaved_changes: *unsaved.is_dirty.read(),

            if *loading_edit.read() {
                ComposerCard {
                    div { class: "py-10 text-center text-sm text-muted-foreground animate-pulse",
                        "Loading pack data…"
                    }
                }
            } else {
                ComposerCard {
                    title: Some("Pack Identity".to_string()),

                    ComposerField { label: "Name".to_string(), required: true,
                        input {
                            class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                            r#type: "text",
                            placeholder: "My Starter Pack",
                            value: "{name}",
                            oninput: move |e| name.set(e.value()),
                        }
                    }

                    ComposerField { label: "Description".to_string(),
                        textarea {
                            class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50 resize-y",
                            rows: "3",
                            placeholder: "Describe what this pack is about...",
                            value: "{description}",
                            oninput: move |e| description.set(e.value()),
                        }
                    }

                    ArticleCoverUploader {
                        cover_url: image_url,
                        label: "Upload Cover Image".to_string(),
                        show_url_input: true,
                    }
                }

                ComposerCard {
                    title: Some(format!("Selected Users ({})", members.read().len())),
                    description: Some("Add at least one account by name, npub, or nprofile.".to_string()),
                    header_right: if !members.read().is_empty() {
                        Some(rsx! {
                            button {
                                r#type: "button",
                                class: "text-xs font-medium text-destructive hover:underline cursor-pointer",
                                onclick: move |_| {
                                    if *show_remove_all_confirm.read() {
                                        members.set(Vec::new());
                                        show_remove_all_confirm.set(false);
                                    } else {
                                        show_remove_all_confirm.set(true);
                                    }
                                },
                                if *show_remove_all_confirm.read() {
                                    "Confirm Remove All?"
                                } else {
                                    "Remove All"
                                }
                            }
                        })
                    } else {
                        None
                    },

                    // Search input
                    div { class: "relative",
                        input {
                            class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                            r#type: "text",
                            placeholder: "Search by name or paste npub/nprofile...",
                            value: "{search_query}",
                            oninput: move |e| {
                                let val = e.value();
                                search_query.set(val.clone());
                                show_remove_all_confirm.set(false);

                                // Direct npub/nprofile paste → add immediately
                                // (synchronous — no staleness checks needed).
                                if val.starts_with("npub") || val.starts_with("nprofile") {
                                    let parsed = if val.starts_with("nprofile") {
                                        // Parse nprofile first to get pubkey + relay hints
                                        Nip19Profile::from_bech32(&val).ok().map(|profile| {
                                            let hex = profile.public_key.to_hex();
                                            let relay_hint =
                                                profile.relays.first().map(|r| r.to_string());
                                            (hex, relay_hint)
                                        })
                                    } else {
                                        // npub
                                        PublicKey::parse(&val).ok().map(|pk| (pk.to_hex(), None))
                                    };
                                    if let Some((hex, relay_hint)) = parsed {
                                        let already_added =
                                            members.read().iter().any(|m| m.pubkey == hex);
                                        if !already_added {
                                            members.write().push(PackMember {
                                                pubkey: hex.clone(),
                                                relay_hint,
                                            });
                                            let hex_for_prefetch = hex.clone();
                                            spawn(async move {
                                                profiles::prefetch_profiles(vec![
                                                    hex_for_prefetch
                                                ])
                                                .await;
                                            });
                                            search_query.set(String::new());
                                        }
                                    }
                                }
                                // Name search runs through the typeahead hook.
                            },
                            onkeypress: move |e: KeyboardEvent| {
                                if e.key() == Key::Enter {
                                    e.prevent_default();
                                }
                            },
                        }

                        // Search results dropdown
                        if !search_results.is_empty() && !search_query.read().is_empty() {
                            div { class: "absolute top-full left-0 right-0 mt-1 bg-card border border-border rounded-xl shadow-lg z-10 max-h-64 overflow-y-auto scrollbar-styled",
                                for result in search_results.iter() {
                                    {
                                        let hex = result.pubkey.to_hex();
                                        let already_added = members.read().iter().any(|m| m.pubkey == hex);
                                        let display = result.display_name.clone()
                                            .or(result.name.clone())
                                            .unwrap_or_else(|| truncate_pubkey(&hex));
                                        let picture = result.picture.clone();
                                        let pk_hex = hex.clone();

                                        rsx! {
                                            div {
                                                key: "{hex}",
                                                class: "flex items-center gap-3 px-3 py-2 hover:bg-accent transition",
                                                if let Some(ref pic) = picture.as_ref().filter(|u| is_valid_http_url(u)) {
                                                    img {
                                                        src: "{pic}",
                                                        alt: "{display}",
                                                        class: "w-8 h-8 rounded-full shrink-0",
                                                    }
                                                } else {
                                                    div { class: "w-8 h-8 rounded-full bg-blue-500/15 flex items-center justify-center shrink-0",
                                                        span { class: "text-sm font-bold text-blue-500",
                                                            "{display.chars().next().unwrap_or('?').to_uppercase()}"
                                                        }
                                                    }
                                                }
                                                div { class: "flex-1 min-w-0",
                                                    span { class: "font-medium text-sm truncate block", "{display}" }
                                                    span { class: "text-xs text-muted-foreground truncate block",
                                                        "{truncate_pubkey(&pk_hex)}"
                                                    }
                                                }
                                                if already_added {
                                                    span { class: "text-xs text-muted-foreground shrink-0", "Added" }
                                                } else {
                                                    button {
                                                        r#type: "button",
                                                        class: "px-2.5 py-1 text-xs font-semibold bg-blue-500 text-white rounded-full hover:bg-blue-600 transition shrink-0 cursor-pointer",
                                                        onclick: {
                                                            let pk = pk_hex.clone();
                                                            move |_| {
                                                                members.write().push(PackMember {
                                                                    pubkey: pk.clone(),
                                                                    relay_hint: None,
                                                                });
                                                                search_query.set(String::new());
                                                            }
                                                        },
                                                        "Add"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        if searching {
                            div { class: "absolute top-full left-0 right-0 mt-1 bg-card border border-border rounded-xl p-3 text-sm text-muted-foreground z-10",
                                "Searching…"
                            }
                        }
                    }

                    // Selected members list
                    if members.read().is_empty() {
                        div { class: "text-center py-8 text-sm text-muted-foreground border border-dashed border-border rounded-xl",
                            p { "No members added yet. Search for users above." }
                        }
                    } else {
                        div { class: "space-y-1.5",
                            for (idx , member) in members.read().iter().enumerate() {
                                SelectedMemberRow {
                                    key: "{member.pubkey}",
                                    pubkey: member.pubkey.clone(),
                                    relay_hint: member.relay_hint.clone(),
                                    index: idx,
                                    total: members.read().len(),
                                    on_remove: move |_| {
                                        members.write().remove(idx);
                                    },
                                    on_move_up: move |_| {
                                        if idx > 0 {
                                            members.write().swap(idx, idx - 1);
                                        }
                                    },
                                    on_move_down: move |_| {
                                        let len = members.read().len();
                                        if idx + 1 < len {
                                            members.write().swap(idx, idx + 1);
                                        }
                                    },
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Selected member row with reorder and remove controls
#[component]
fn SelectedMemberRow(
    pubkey: String,
    relay_hint: Option<String>,
    index: usize,
    total: usize,
    on_remove: EventHandler<MouseEvent>,
    on_move_up: EventHandler<MouseEvent>,
    on_move_down: EventHandler<MouseEvent>,
) -> Element {
    let profile = profiles::get_profile(&pubkey);
    let display_name = profile
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&pubkey));
    let picture = profile.as_ref().and_then(|p| p.picture.clone());

    rsx! {
        div { class: "flex items-center gap-3 px-3 py-2 bg-card border border-border rounded-lg",
            // Reorder buttons
            div { class: "flex flex-col shrink-0",
                button {
                    r#type: "button",
                    aria_label: "Move member up",
                    class: "p-1 hover:bg-accent rounded-lg transition text-muted-foreground disabled:opacity-30 cursor-pointer",
                    disabled: index == 0,
                    onclick: on_move_up,
                    ChevronUpIcon { class: "w-3.5 h-3.5".to_string() }
                }
                button {
                    r#type: "button",
                    aria_label: "Move member down",
                    class: "p-1 hover:bg-accent rounded-lg transition text-muted-foreground disabled:opacity-30 cursor-pointer",
                    disabled: index + 1 >= total,
                    onclick: on_move_down,
                    ChevronDownIcon { class: "w-3.5 h-3.5".to_string() }
                }
            }

            // Avatar
            if let Some(ref pic) = picture.as_ref().filter(|u| is_valid_http_url(u)) {
                img {
                    src: "{pic}",
                    alt: "{display_name}",
                    class: "w-9 h-9 rounded-full shrink-0",
                }
            } else {
                div { class: "w-9 h-9 rounded-full bg-primary/20 flex items-center justify-center shrink-0",
                    span { class: "text-sm font-bold text-primary",
                        "{display_name.chars().next().unwrap_or('?').to_uppercase()}"
                    }
                }
            }

            // Info
            div { class: "flex-1 min-w-0",
                span { class: "font-medium text-sm truncate block", "{display_name}" }
                if let Some(ref hint) = relay_hint {
                    span { class: "text-xs text-muted-foreground truncate block", "{hint}" }
                }
            }

            // Remove button
            button {
                class: "p-2 hover:bg-accent rounded-lg transition text-destructive shrink-0",
                aria_label: "Remove member",
                onclick: on_remove,
                crate::components::icons::XMarkAltIcon { class: "w-4 h-4".to_string() }
            }
        }
    }
}
