//! Create & Edit NIP-72 Moderated Community Page (`/communities/new?:naddr`)
//!
//! Supports both creating a new kind `34550` community definition and editing an
//! existing community owned by the current signer. Satisfies `source_hygiene.rs`
//! Rule 13 (semantic tokens + `ComposerShell`'s unified `HAS_SIGNER` gate).

use crate::components::composer::{
    ComposerCard, ComposerField, ComposerShell, ComposerTagChips, ComposerWidth, NostrOptionsCaps,
    NostrOptionsState, NostrPublishOptionsBar,
};
use crate::components::icons::{CloseIcon, PlusIcon, ShieldIcon, TrashIcon};
use crate::components::{MediaUploader, ResilientImage, RichContent, UserAvatar};
use crate::hooks::{calculate_multi_hash, use_stale_guard, use_unsaved_changes};
use crate::services::search::profile_search::search_cached_profiles;
use crate::stores::community_store::{
    fetch_community_by_naddr, publish_community_definition, CommunityDefinitionParams,
    CommunityRelay, CommunityRelayMarker, KIND_COMMUNITY_DEFINITION,
};
use crate::stores::pinned_communities::pin_community;
use crate::stores::profiles;
use crate::utils::format::format_npub_short;
use crate::utils::nips::nip19::parse_pubkey;
use crate::utils::validation::is_valid_http_url;
use dioxus::prelude::*;
use nostr_sdk::prelude::{EventBuilder, Kind, RelayUrl, Tag};

#[component]
pub fn CommunityNew(#[props(default)] naddr: Option<String>) -> Element {
    let is_edit = naddr.as_deref().is_some_and(|s| !s.trim().is_empty());

    let mut identifier = use_signal(String::new);
    let mut name = use_signal(String::new);
    let mut description = use_signal(String::new);
    let mut image_url = use_signal(String::new);
    let mut banner_url = use_signal(String::new);
    let mut rules = use_signal(String::new);
    let mut rules_preview = use_signal(|| false);
    let mut categories = use_signal(Vec::<String>::new);
    let mut moderator_input = use_signal(String::new);
    let mut moderators = use_signal(Vec::<String>::new);
    let mut relay_url_input = use_signal(String::new);
    let mut relay_marker_input = use_signal(|| "all".to_string());
    let mut relays = use_signal(Vec::<CommunityRelay>::new);
    let nostr_options = use_signal(NostrOptionsState::default);

    let mut loading_existing = use_signal(|| is_edit);
    let mut creating = use_signal(|| false);
    let mut error = use_signal(|| Option::<String>::None);
    let load_guard = use_stale_guard();

    // Load existing community when editing (`/communities/new?naddr=...`)
    let naddr_for_load = naddr.clone();
    use_effect(use_reactive(&naddr_for_load, move |addr_opt| {
        let Some(addr) = addr_opt.filter(|s| !s.trim().is_empty()) else {
            loading_existing.set(false);
            return;
        };
        let stamp = load_guard.bump();
        loading_existing.set(true);
        spawn(async move {
            match fetch_community_by_naddr(&addr).await {
                Ok(Some(comm)) => {
                    if load_guard.is_stale(stamp) {
                        return;
                    }
                    identifier.set(comm.d_tag.clone());
                    name.set(comm.name.clone().unwrap_or_else(|| comm.d_tag.clone()));
                    description.set(comm.description.clone().unwrap_or_default());
                    image_url.set(comm.image.clone().unwrap_or_default());
                    banner_url.set(comm.banner.clone().unwrap_or_default());
                    rules.set(comm.rules.clone().unwrap_or_default());
                    categories.write().clone_from(&comm.categories);
                    moderators.set(comm.moderators.clone());
                    relays.set(comm.relays.clone());
                }
                Ok(None) => {
                    if !load_guard.is_stale(stamp) {
                        error.set(Some("Community not found for editing.".to_string()));
                    }
                }
                Err(e) => {
                    if !load_guard.is_stale(stamp) {
                        error.set(Some(format!("Failed to load community: {e}")));
                    }
                }
            }
            if !load_guard.is_stale(stamp) {
                loading_existing.set(false);
            }
        });
    }));

    let content_hash = use_memo(move || {
        let mods_joined = moderators.read().join("\n");
        let cats_joined = categories.read().join(",");
        let relays_joined = relays
            .read()
            .iter()
            .map(|r| format!("{}:{:?}", r.url, r.marker))
            .collect::<Vec<_>>()
            .join("\n");
        calculate_multi_hash(&[
            &identifier.read(),
            &name.read(),
            &description.read(),
            &image_url.read(),
            &banner_url.read(),
            &rules.read(),
            &cats_joined,
            &mods_joined,
            &relays_joined,
        ])
    });
    let unsaved = use_unsaved_changes(content_hash);
    let nav = navigator();

    // Live cached profile suggestions when typing in the moderator input
    let mod_suggestions = {
        let q = moderator_input.read().trim().to_string();
        if q.len() >= 2 && !q.starts_with("npub1") && !q.starts_with("nprofile1") {
            let existing = moderators.read().clone();
            search_cached_profiles(&q, 5, &[], &[])
                .into_iter()
                .filter(|p| {
                    let hex = p.pubkey.to_hex();
                    !existing.iter().any(|m| m.eq_ignore_ascii_case(&hex))
                })
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        }
    };

    let mut add_moderator_hex = move |hex: String| {
        let lower = hex.to_ascii_lowercase();
        if !moderators
            .peek()
            .iter()
            .any(|m| m.eq_ignore_ascii_case(&lower))
        {
            moderators.write().push(lower);
        }
        moderator_input.set(String::new());
        error.set(None);
    };

    let handle_add_moderator = move |_| {
        let raw = moderator_input.read().trim().to_string();
        if raw.is_empty() {
            return;
        }
        match parse_pubkey(&raw) {
            Some(pk) => add_moderator_hex(pk.to_hex()),
            None => {
                error.set(Some(
                    "Enter a valid npub1…, nprofile1…, 64-char hex pubkey, or pick a profile below."
                        .to_string(),
                ));
            }
        }
    };

    let handle_add_relay = move |_| {
        let raw = relay_url_input.read().trim().to_string();
        if raw.is_empty() {
            return;
        }
        let normalized_input = if raw.starts_with("wss://") || raw.starts_with("ws://") {
            raw
        } else {
            format!("wss://{raw}")
        };
        let parsed = match RelayUrl::parse(&normalized_input) {
            Ok(u) => u.to_string(),
            Err(_) => {
                error.set(Some(
                    "Invalid relay URL. Use a wss:// relay address.".to_string(),
                ));
                return;
            }
        };
        let marker = match relay_marker_input.read().as_str() {
            "author" => Some(CommunityRelayMarker::Author),
            "requests" => Some(CommunityRelayMarker::Requests),
            "approvals" => Some(CommunityRelayMarker::Approvals),
            _ => None,
        };
        if !relays
            .peek()
            .iter()
            .any(|r| r.url.eq_ignore_ascii_case(&parsed) && r.marker == marker)
        {
            relays.write().push(CommunityRelay {
                url: parsed,
                marker,
            });
        }
        relay_url_input.set(String::new());
        error.set(None);
    };

    let handle_submit = use_callback(move |_: ()| {
        if *creating.peek() || *loading_existing.peek() {
            return;
        }
        let id = identifier.read().trim().to_string();
        let n = name.read().trim().to_string();
        let desc = description.read().trim().to_string();
        let img = image_url.read().trim().to_string();
        let ban = banner_url.read().trim().to_string();
        let r = rules.read().trim().to_string();
        let cats = categories.read().clone();
        let mods = moderators.read().clone();
        let relay_list = relays.read().clone();
        let opts_state = nostr_options.read().clone();
        let pub_opts = opts_state.to_publish_options();

        if id.is_empty() {
            error.set(Some("Identifier is required".to_string()));
            return;
        }
        if n.is_empty() {
            error.set(Some("Name is required".to_string()));
            return;
        }
        if !id
            .chars()
            .all(|c| c.is_alphanumeric() || c == '-' || c == '_')
        {
            error.set(Some(
                "Identifier can only contain letters, numbers, dashes, and underscores".to_string(),
            ));
            return;
        }

        creating.set(true);
        error.set(None);
        spawn(async move {
            let params = CommunityDefinitionParams {
                identifier: &id,
                name: &n,
                description: (!desc.is_empty()).then_some(desc.as_str()),
                image: (!img.is_empty()).then_some(img.as_str()),
                image_dims: None,
                banner: (!ban.is_empty()).then_some(ban.as_str()),
                rules: (!r.is_empty()).then_some(r.as_str()),
                categories: &cats,
                moderators: &mods,
                relays: &relay_list,
            };
            let extra_tags = pub_opts.to_nostr_tags();
            match publish_community_definition(&params, extra_tags).await {
                Ok((_event_id, published_naddr)) => {
                    unsaved.mark_saved(*content_hash.read());
                    // Auto-pin newly created communities for the owner
                    if !is_edit
                        && let Some(owner_pk) = crate::stores::auth_store::get_pubkey()
                    {
                        let coord = format!("{KIND_COMMUNITY_DEFINITION}:{owner_pk}:{id}");
                        let _ = pin_community(coord).await;
                    }
                    // Optional "Promote to feed" Kind 1 announcement
                    if opts_state.promote_to_feed && !published_naddr.is_empty() {
                        let summary_line = if desc.is_empty() {
                            format!("Launched a new community: {n}\n\nnostr:{published_naddr}")
                        } else {
                            format!("{n} — {desc}\n\nnostr:{published_naddr}")
                        };
                        let note_builder = EventBuilder::new(Kind::TextNote, summary_line)
                            .tag(Tag::custom("q", vec![published_naddr.clone()]));
                        let _ = crate::stores::publish_queue::enqueue_builder(
                            note_builder,
                            crate::stores::publish_queue::types::QueueEventType::Note,
                        )
                        .await;
                    }

                    if !published_naddr.is_empty() {
                        nav.push(crate::route_paths::community_page(&(published_naddr)));
                    } else {
                        nav.push(crate::route_paths::communities());
                    }
                }
                Err(e) => {
                    error.set(Some(e));
                    creating.set(false);
                }
            }
        });
    });

    let can_submit = !*creating.read()
        && !*loading_existing.read()
        && !identifier.read().trim().is_empty()
        && !name.read().trim().is_empty();

    let back_target: Option<NavigationTarget> = match naddr.clone().filter(|s| !s.trim().is_empty()) {
        Some(addr) => Some(crate::route_paths::community_page(&(addr)).into()),
        None => Some(crate::route_paths::communities().into()),
    };

    rsx! {
        ComposerShell {
            action_icon: Some(rsx! { crate::components::icons::UsersIcon { class: "w-4 h-4".to_string() } }),
            action_accent: Some("bg-indigo-500/12 text-indigo-600 dark:text-indigo-400"),
            title: if is_edit { "Edit Community".to_string() } else { "Create Community".to_string() },
            subtitle: Some("NIP-72 Kind 34550 · Moderated community".to_string()),
            width: ComposerWidth::Standard,
            back_route: back_target,
            submit_label: if is_edit { "Save Changes".to_string() } else { "Create Community".to_string() },
            submitting_label: if is_edit { "Saving…".to_string() } else { "Creating…".to_string() },
            can_submit,
            is_submitting: *creating.read(),
            on_submit: handle_submit,
            error: error.read().clone(),
            on_dismiss_error: move |_| error.set(None),
            has_unsaved_changes: *unsaved.is_dirty.read(),

            if *loading_existing.read() {
                div { class: "p-8 text-center text-sm text-muted-foreground",
                    "Loading community definition…"
                }
            } else {
                form {
                    class: "space-y-5",
                    onsubmit: move |e| {
                        e.prevent_default();
                        handle_submit.call(());
                    },

                    ComposerCard {
                        title: Some("Community Identity".to_string()),

                        ComposerField {
                            label: "Identifier (slug)".to_string(),
                            required: true,
                            helper: Some(if is_edit {
                                "Locked — the identifier defines this community's permanent Nostr coordinate.".to_string()
                            } else {
                                "Unique slug using letters, numbers, dashes, or underscores.".to_string()
                            }),
                            input {
                                class: "w-full px-3.5 py-2.5 border border-border rounded-xl bg-background font-mono text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/40 disabled:opacity-60",
                                r#type: "text",
                                placeholder: "rust-nostr",
                                value: "{identifier}",
                                disabled: *creating.read() || is_edit,
                                oninput: move |evt| identifier.set(evt.value()),
                            }
                        }

                        ComposerField {
                            label: "Name".to_string(),
                            required: true,
                            input {
                                class: "w-full px-3.5 py-2.5 border border-border rounded-xl bg-background text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                r#type: "text",
                                placeholder: "Rust & Nostr Builders",
                                value: "{name}",
                                disabled: *creating.read(),
                                oninput: move |evt| name.set(evt.value()),
                            }
                        }

                        ComposerField { label: "Description".to_string(),
                            textarea {
                                class: "w-full px-3.5 py-2.5 border border-border rounded-xl bg-background text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/40 min-h-[96px] resize-y",
                                placeholder: "What is your community about?",
                                value: "{description}",
                                disabled: *creating.read(),
                                oninput: move |evt| description.set(evt.value()),
                            }
                        }

                        ComposerField { label: "Categories & Topics".to_string(),
                            ComposerTagChips {
                                tags: categories,
                                placeholder: "Add topics (nostr, bitcoin, rust, art)…".to_string(),
                                suggestions: vec![
                                    "nostr".to_string(),
                                    "bitcoin".to_string(),
                                    "tech".to_string(),
                                    "art".to_string(),
                                    "music".to_string(),
                                    "gaming".to_string(),
                                ],
                            }
                        }
                    }

                    ComposerCard {
                        title: Some("Visual Branding".to_string()),

                        ComposerField { label: "Banner Image".to_string(),
                            div { class: "space-y-2.5",
                                if is_valid_http_url(banner_url.read().trim()) {
                                    div { class: "relative rounded-xl overflow-hidden border border-border aspect-[4/1]",
                                        ResilientImage {
                                            url: banner_url.read().trim().to_string(),
                                            alt: "Community banner preview".to_string(),
                                            class: "w-full h-full object-cover".to_string(),
                                        }
                                        button {
                                            r#type: "button",
                                            aria_label: "Remove banner",
                                            class: "absolute top-2 right-2 p-1.5 rounded-full bg-background/85 backdrop-blur-sm hover:bg-background text-foreground transition cursor-pointer",
                                            onclick: move |_| banner_url.set(String::new()),
                                            TrashIcon { class: "w-4 h-4".to_string() }
                                        }
                                    }
                                }
                                input {
                                    class: "w-full px-3.5 py-2.5 border border-border rounded-xl bg-background text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                    r#type: "url",
                                    placeholder: "https://example.com/banner.jpg or upload below",
                                    value: "{banner_url}",
                                    disabled: *creating.read(),
                                    oninput: move |evt| banner_url.set(evt.value()),
                                }
                                MediaUploader {
                                    accept: "image/*",
                                    button_label: "Upload Banner to Blossom".to_string(),
                                    on_upload: move |url: String| banner_url.set(url),
                                }
                            }
                        }

                        ComposerField { label: "Avatar Icon".to_string(),
                            div { class: "space-y-2.5",
                                if is_valid_http_url(image_url.read().trim()) {
                                    div { class: "flex items-center gap-3",
                                        ResilientImage {
                                            url: image_url.read().trim().to_string(),
                                            alt: "Community avatar preview".to_string(),
                                            class: "w-14 h-14 rounded-xl object-cover border border-border".to_string(),
                                        }
                                        button {
                                            r#type: "button",
                                            class: "px-3 py-1.5 rounded-lg border border-border hover:bg-accent text-xs font-medium text-destructive cursor-pointer",
                                            onclick: move |_| image_url.set(String::new()),
                                            "Remove icon"
                                        }
                                    }
                                }
                                input {
                                    class: "w-full px-3.5 py-2.5 border border-border rounded-xl bg-background text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                    r#type: "url",
                                    placeholder: "https://example.com/icon.png or upload below",
                                    value: "{image_url}",
                                    disabled: *creating.read(),
                                    oninput: move |evt| image_url.set(evt.value()),
                                }
                                MediaUploader {
                                    accept: "image/*",
                                    button_label: "Upload Icon to Blossom".to_string(),
                                    on_upload: move |url: String| image_url.set(url),
                                }
                            }
                        }
                    }

                    ComposerCard {
                        title: Some("Guidelines & Moderators".to_string()),
                        description: Some("You are automatically the community owner. Moderators can approve/remove posts, manage members, and pin posts.".to_string()),

                        ComposerField { label: "Community Rules".to_string(),
                            div { class: "space-y-2",
                                div { class: "flex items-center justify-end gap-1",
                                    button {
                                        r#type: "button",
                                        class: if !*rules_preview.read() {
                                            "px-2.5 py-1 rounded-lg bg-secondary text-secondary-foreground text-xs font-medium cursor-pointer"
                                        } else {
                                            "px-2.5 py-1 rounded-lg text-muted-foreground hover:bg-accent text-xs font-medium cursor-pointer"
                                        },
                                        onclick: move |_| rules_preview.set(false),
                                        "Write"
                                    }
                                    button {
                                        r#type: "button",
                                        class: if *rules_preview.read() {
                                            "px-2.5 py-1 rounded-lg bg-secondary text-secondary-foreground text-xs font-medium cursor-pointer"
                                        } else {
                                            "px-2.5 py-1 rounded-lg text-muted-foreground hover:bg-accent text-xs font-medium cursor-pointer"
                                        },
                                        onclick: move |_| rules_preview.set(true),
                                        "Preview"
                                    }
                                }
                                if *rules_preview.read() {
                                    div { class: "min-h-[100px] p-3.5 rounded-xl border border-border bg-muted/20 text-sm",
                                        if rules.read().trim().is_empty() {
                                            span { class: "text-muted-foreground italic", "No rules entered yet." }
                                        } else {
                                            RichContent {
                                                content: rules.read().clone(),
                                                tags: Vec::new(),
                                            }
                                        }
                                    }
                                } else {
                                    textarea {
                                        class: "w-full px-3.5 py-2.5 border border-border rounded-xl bg-background text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/40 min-h-[110px] resize-y",
                                        placeholder: "1. Be respectful\n2. Stay on topic\n3. No spam",
                                        value: "{rules}",
                                        disabled: *creating.read(),
                                        oninput: move |evt| rules.set(evt.value()),
                                    }
                                }
                            }
                        }

                        ComposerField {
                            label: "Moderators".to_string(),
                            helper: Some("Search cached profiles or paste an npub1…, nprofile1…, or 64-char hex pubkey.".to_string()),
                            div { class: "space-y-2.5",
                                div { class: "flex gap-2",
                                    input {
                                        class: "flex-1 px-3.5 py-2.5 border border-border rounded-xl bg-background focus:outline-hidden focus:ring-2 focus:ring-primary/40 text-sm",
                                        r#type: "text",
                                        placeholder: "Search name or paste npub1… / hex",
                                        value: "{moderator_input}",
                                        disabled: *creating.read(),
                                        oninput: move |evt| moderator_input.set(evt.value()),
                                    }
                                    button {
                                        r#type: "button",
                                        class: "px-4 py-2 bg-secondary hover:bg-secondary/80 text-secondary-foreground rounded-xl text-sm font-medium transition disabled:opacity-50 cursor-pointer",
                                        disabled: *creating.read() || moderator_input.read().trim().is_empty(),
                                        onclick: handle_add_moderator,
                                        "Add"
                                    }
                                }

                                if !mod_suggestions.is_empty() {
                                    div { class: "rounded-xl border border-border bg-popover shadow-sm divide-y divide-border/60 overflow-hidden",
                                        for prof in mod_suggestions.iter() {
                                            {
                                                let hex = prof.pubkey.to_hex();
                                                let label = prof.get_display_name();
                                                let pic = prof.picture.clone();
                                                let nip05 = prof.nip05.clone();
                                                let short = format_npub_short(&hex);
                                                rsx! {
                                                    button {
                                                        key: "sug-{hex}",
                                                        r#type: "button",
                                                        class: "w-full flex items-center gap-2.5 px-3 py-2 text-left hover:bg-accent transition cursor-pointer",
                                                        onclick: move |_| add_moderator_hex(hex.clone()),
                                                        UserAvatar {
                                                            picture: pic,
                                                            name: label.clone(),
                                                            class: "w-7 h-7 rounded-full shrink-0".to_string(),
                                                        }
                                                        div { class: "min-w-0 flex-1",
                                                            div { class: "text-xs font-semibold truncate", "{label}" }
                                                            div { class: "text-[11px] text-muted-foreground truncate",
                                                                if let Some(n) = nip05 { "{n}" } else { "{short}" }
                                                            }
                                                        }
                                                        PlusIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }

                                if !moderators.read().is_empty() {
                                    div { class: "space-y-2",
                                        for mod_pk in moderators.read().iter() {
                                            {
                                                let meta = profiles::get_profile_tracked(mod_pk);
                                                let mod_name = meta
                                                    .as_ref()
                                                    .and_then(profiles::display_name_or_name)
                                                    .unwrap_or_else(|| format_npub_short(mod_pk));
                                                let mod_pic = meta.as_ref().and_then(|m| m.picture.clone());
                                                let short_id = format_npub_short(mod_pk);
                                                let pk_rm = mod_pk.clone();
                                                rsx! {
                                                    div {
                                                        key: "mod-{mod_pk}",
                                                        class: "flex items-center justify-between p-2.5 bg-muted/40 border border-border/70 rounded-xl",
                                                        div { class: "flex items-center gap-2.5 min-w-0",
                                                            UserAvatar {
                                                                picture: mod_pic,
                                                                name: mod_name.clone(),
                                                                class: "w-8 h-8 rounded-full shrink-0".to_string(),
                                                            }
                                                            div { class: "min-w-0",
                                                                div { class: "text-xs font-semibold truncate flex items-center gap-1",
                                                                    "{mod_name}"
                                                                    ShieldIcon { class: "w-3 h-3 text-primary shrink-0".to_string() }
                                                                }
                                                                div { class: "text-[11px] font-mono text-muted-foreground truncate",
                                                                    "{short_id}"
                                                                }
                                                            }
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            aria_label: "Remove moderator",
                                                            class: "p-1.5 hover:bg-destructive/12 text-destructive rounded-lg transition cursor-pointer shrink-0",
                                                            onclick: move |_| {
                                                                moderators.write().retain(|p| p != &pk_rm);
                                                            },
                                                            CloseIcon { class: "w-4 h-4".to_string() }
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

                    ComposerCard {
                        title: Some("Community Relays (NIP-72)".to_string()),
                        description: Some("Optional preferred relays with NIP-72 role markers (author, requests, approvals).".to_string()),

                        div { class: "space-y-2.5",
                            div { class: "flex flex-col sm:flex-row gap-2",
                                input {
                                    class: "flex-1 px-3.5 py-2.5 border border-border rounded-xl bg-background font-mono text-xs focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                    r#type: "text",
                                    placeholder: "wss://relay.example.com",
                                    value: "{relay_url_input}",
                                    disabled: *creating.read(),
                                    oninput: move |e| relay_url_input.set(e.value()),
                                }
                                select {
                                    class: "px-3 py-2.5 border border-border rounded-xl bg-background text-xs focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                    value: "{relay_marker_input}",
                                    onchange: move |e| relay_marker_input.set(e.value()),
                                    option { value: "all", "All roles" }
                                    option { value: "requests", "requests (posts/joins)" }
                                    option { value: "approvals", "approvals (moderation)" }
                                    option { value: "author", "author (definition)" }
                                }
                                button {
                                    r#type: "button",
                                    class: "px-4 py-2 bg-secondary hover:bg-secondary/80 text-secondary-foreground rounded-xl text-xs font-medium transition disabled:opacity-50 cursor-pointer shrink-0",
                                    disabled: *creating.read() || relay_url_input.read().trim().is_empty(),
                                    onclick: handle_add_relay,
                                    "Add Relay"
                                }
                            }
                            if !relays.read().is_empty() {
                                div { class: "space-y-1.5",
                                    for (idx, relay) in relays.read().iter().enumerate() {
                                        {
                                            let marker_label = relay
                                                .marker
                                                .map(|m| m.as_str())
                                                .unwrap_or("all");
                                            rsx! {
                                                div {
                                                    key: "rel-{idx}-{relay.url}",
                                                    class: "flex items-center justify-between gap-2 px-3 py-2 rounded-xl bg-muted/40 border border-border/70 text-xs",
                                                    div { class: "flex items-center gap-2 min-w-0",
                                                        span { class: "font-mono truncate", "{relay.url}" }
                                                        span { class: "px-2 py-0.5 rounded-full bg-primary/12 text-primary text-[10px] font-semibold shrink-0",
                                                            "{marker_label}"
                                                        }
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        aria_label: "Remove relay",
                                                        class: "p-1 rounded-lg hover:bg-destructive/12 text-destructive cursor-pointer shrink-0",
                                                        onclick: move |_| {
                                                            let mut list = relays.write();
                                                            if idx < list.len() {
                                                                list.remove(idx);
                                                            }
                                                        },
                                                        CloseIcon { class: "w-3.5 h-3.5".to_string() }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    NostrPublishOptionsBar {
                        state: nostr_options,
                        caps: NostrOptionsCaps::LONGFORM,
                        event_kind: KIND_COMMUNITY_DEFINITION,
                    }
                }
            }
        }
    }
}
