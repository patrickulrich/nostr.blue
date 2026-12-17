use crate::components::{ArticleContent, ClientInitializing, ReplyComposer, ThreadedComment};
use crate::hooks::{use_author_metadata, use_mute_block_cache, use_relay_subscription, use_stale_guard};
use crate::utils::nips_registry::registry;
use crate::routes::Route;
use crate::stores::nostr_client;
use crate::utils::{build_thread_tree, truncate_pubkey};
use dioxus::prelude::*;
use nostr_sdk::prelude::*;
use nostr::event::Event as NostrEvent;
use std::time::Duration;
use crate::components::{ShareModal, ShareTarget};

/// Load a registry spec's metadata and lazily fetch its bundled markdown body.
#[allow(clippy::too_many_arguments)]
async fn load_registry_spec(
    spec: &'static registry::SupportedSpec,
    stale: crate::hooks::use_stale_guard::StaleGuard,
    token: u64,
    mut nip_title: Signal<String>,
    mut nip_content: Signal<Option<String>>,
    mut spec_source: Signal<Option<registry::SpecType>>,
    mut nip_kind: Signal<Option<String>>,
    mut nip_upstream_url: Signal<Option<String>>,
    mut loading: Signal<bool>,
) {
    nip_title.set(format!("{}: {}", spec.badge(), spec.title));
    spec_source.set(Some(spec.spec_type));
    nip_kind.set(spec.kinds.map(|s| s.to_string()));
    nip_upstream_url.set(if spec.upstream_url.is_empty() {
        None
    } else {
        Some(spec.upstream_url.to_string())
    });
    match registry::load_spec_notes(spec).await {
        Ok(content) => {
            if stale.current() == token {
                nip_content.set(content);
                loading.set(false);
            }
        }
        Err(e) => {
            log::warn!("Failed to load bundled spec notes for {}: {}", spec.badge(), e);
            if stale.current() == token {
                nip_content.set(None);
                loading.set(false);
            }
        }
    }
}

/// NIP detail page - displays either an official NIP from GitHub or a custom NIP from Nostr
#[component]
pub fn NipDetail(nip_id: String) -> Element {
    let mut nip_content = use_signal(|| None::<String>);
    let mut spec_source = use_signal(|| None::<registry::SpecType>);
    let mut nip_title = use_signal(String::new);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let mut is_custom = use_signal(|| false);
    let mut custom_event = use_signal(|| None::<NostrEvent>);
    let mut related_kinds = use_signal(Vec::<String>::new);
    // Registry-spec fields (not used for custom NIPs).
    let nip_kind = use_signal(|| None::<String>);
    let nip_upstream_url = use_signal(|| None::<String>);
    let author_pubkey = use_memo(move || custom_event.read().as_ref().map(|e| e.pubkey.to_hex()));
    let author_metadata = use_author_metadata(author_pubkey.read().clone().unwrap_or_default());
    let mut comments = use_signal(Vec::<NostrEvent>::new);
    let mut loading_comments = use_signal(|| false);
    let mut show_comment_composer = use_signal(|| false);
    let mut show_share_modal = use_signal(|| false);
    let mut is_liking = use_signal(|| false);
    let mut is_liked = use_signal(|| false);
    let mut like_count = use_signal(|| 0usize);
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let (cached_muted_posts, cached_blocked_users, cached_muted_words) = use_mute_block_cache();
    let nip_id_for_render = nip_id.clone();
    let load_stale = use_stale_guard();
    use_effect(move || {
        let id = nip_id.clone();
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        let token = load_stale.bump();
        spawn(async move {
            loading.set(true);
            error.set(None);
            spec_source.set(None);
            nip_content.set(None);
            // Custom NIP (Nostr event).
            if id.starts_with("naddr") {
                is_custom.set(true);
                if !client_initialized {
                    log::info!("Waiting for client initialization before loading custom NIP...");
                    return;
                }
                match nostr_client::fetch_custom_nip_by_naddr(&id).await {
                    Ok(Some(event)) => {
                        let title = event
                            .tags
                            .iter()
                            .find(|t| t.kind() == "title")
                            .and_then(|t| t.content().map(|s| s.to_string()))
                            .unwrap_or_else(|| "Custom NIP".to_string());
                        let kinds: Vec<String> = event
                            .tags
                            .iter()
                            .filter(|t| {
                                t.kind() == "k"
                            })
                            .filter_map(|t| t.content().map(|s| s.to_string()))
                            .collect();
                        nip_title.set(title);
                        nip_content.set(Some(event.content.clone()));
                        // Custom NIPs (kind 30817) may cross-reference any spec
                        // family. Setting `Nip` here would mis-rewrite a bare
                        // `04.md` link as NIP-04; `None` leaves cross-links as
                        // upstream URLs, which is safe for arbitrary content.
                        spec_source.set(None);
                        related_kinds.set(kinds);
                        custom_event.set(Some(event.clone()));
                        loading.set(false);
                    }
                    Ok(None) => {
                        error.set(Some("Custom NIP not found".to_string()));
                        loading.set(false);
                    }
                    Err(e) => {
                        error.set(Some(e));
                        loading.set(false);
                    }
                }
                return;
            }
            // Registry spec (metadata synchronous; markdown loaded lazily from bundled asset).
            is_custom.set(false);
            match registry::find(&id) {
                Some(spec) => {
                    load_registry_spec(
                        spec,
                        load_stale,
                        token,
                        nip_title,
                        nip_content,
                        spec_source,
                        nip_kind,
                        nip_upstream_url,
                        loading,
                    )
                    .await;
                }
                None => {
                    error.set(Some(format!("Unknown specification: {id}")));
                    loading.set(false);
                }
            }
        });
    });
    use_effect(move || {
        let event = custom_event.read();
        if let Some(e) = event.as_ref() {
            let event_id = e.id;
            let coord = e.tags.identifier().map(|d| {
                format!("{}:{}:{}", e.kind.as_u16(), e.pubkey.to_hex(), d)
            });
            spawn(async move {
                loading_comments.set(true);
                let mut filters = vec![Filter::new().kind(Kind::Comment).event(event_id).limit(500)];
                if let Some(coord_str) = coord {
                    filters.push(
                        Filter::new()
                            .kind(Kind::Comment)
                            .custom_tag(SingleLetterTag::UPPERCASE_A, coord_str.clone())
                            .limit(500),
                    );
                    filters.push(
                        Filter::new()
                            .kind(Kind::Comment)
                            .custom_tag(SingleLetterTag::LOWERCASE_A, coord_str)
                            .limit(500),
                    );
                }
                let mut merged: std::collections::HashMap<EventId, NostrEvent> =
                    std::collections::HashMap::new();
                for filter in filters {
                    match nostr_client::fetch_events_aggregated(filter, Duration::from_secs(10))
                        .await
                    {
                        Ok(batch) => {
                            for ev in batch {
                                merged.insert(ev.id, ev);
                            }
                        }
                        Err(e) => {
                            log::error!("Failed to fetch comments: {}", e);
                        }
                    }
                }
                let mut comment_events: Vec<NostrEvent> = merged.into_values().collect();
                comment_events.sort_by_key(|a| a.created_at);
                log::info!("Loaded {} comments for custom NIP", comment_events.len());
                comments.set(comment_events);
                loading_comments.set(false);
            });
        }
    });

    {
        let custom_event_id = custom_event.read().as_ref().map(|e| e.id);
        let comment_since = crate::hooks::use_pinned_since(custom_event_id);
        let comment_filter_e = custom_event_id.map(|id| {
            Filter::new()
                .kind(Kind::Comment)
                .event(id)
                .since(comment_since)
                .limit(0)
        });
        let comment_filter_upper_a = custom_event.read().as_ref().and_then(|event| {
            event.tags.identifier().map(|d| {
                Filter::new()
                    .kind(Kind::Comment)
                    .custom_tag(
                        SingleLetterTag::UPPERCASE_A,
                        format!("{}:{}:{}", event.kind.as_u16(), event.pubkey.to_hex(), d),
                    )
                    .since(comment_since)
                    .limit(0)
            })
        });
        use_relay_subscription(comment_filter_e, move |event: &nostr::event::Event| {
            let already_exists = comments.read().iter().any(|e| e.id == event.id);
            if !already_exists {
                log::info!(
                    "New comment received via streaming: {}",
                    event.id.to_hex()
                );
                comments.write().push(event.clone());
            }
        });
        use_relay_subscription(comment_filter_upper_a, move |event: &nostr::event::Event| {
            let already_exists = comments.read().iter().any(|e| e.id == event.id);
            if !already_exists {
                comments.write().push(event.clone());
            }
        });
    }

    use_effect(move || {
        let event = custom_event.read();
        if let Some(e) = event.as_ref() {
            let event_id = e.id;
            let current_user_pubkey = crate::stores::signer::SIGNER_INFO
                .read()
                .as_ref()
                .map(|info| info.public_key.clone());
            spawn(async move {
                let filter = Filter::new()
                    .kind(Kind::Reaction)
                    .event(event_id)
                    .limit(1000);
                match nostr_client::fetch_events_aggregated(filter, Duration::from_secs(10)).await {
                    Ok(mut reactions) => {
                        // NIP-25: deduplicate per reactor pubkey (newest wins).
                        reactions.sort_by(|a, b| {
                            b.created_at.cmp(&a.created_at).then_with(|| a.id.cmp(&b.id))
                        });
                        let mut seen_authors = std::collections::HashSet::new();
                        let mut positive_count = 0usize;
                        let mut user_has_liked = false;
                        for r in &reactions {
                            if !seen_authors.insert(r.pubkey) {
                                continue;
                            }
                            let c = r.content.trim();
                            let is_positive = c == "+" || c == "❤️" || c == "👍" || c.is_empty();
                            if is_positive {
                                positive_count += 1;
                            }
                            if let Some(ref user_pk) = current_user_pubkey
                                && r.pubkey.to_hex() == *user_pk
                            {
                                user_has_liked = is_positive;
                            }
                        }
                        like_count.set(positive_count);
                        if current_user_pubkey.is_some() {
                            is_liked.set(user_has_liked);
                        }
                    }
                    Err(e) => {
                        log::error!("Failed to fetch reactions: {}", e);
                    }
                }
            });
        }
    });
    let handle_like = move |_| {
        if !has_signer || *is_liking.read() || *is_liked.read() {
            return;
        }
        let event = custom_event.read();
        if let Some(e) = event.as_ref() {
            let event_id = e.id;
            let event_pubkey = e.pubkey;
            is_liking.set(true);
            spawn(async move {
                match nostr_client::publish_reaction(
                    event_id.to_hex(),
                    event_pubkey.to_hex(),
                    "+".to_string(),
                    None,
                )
                .await
                {
                    Ok(_) => {
                        is_liked.set(true);
                        let new_count = *like_count.peek() + 1;
                        like_count.set(new_count);
                    }
                    Err(e) => {
                        log::error!("Failed to like: {}", e);
                    }
                }
                is_liking.set(false);
            });
        }
    };
    let comment_tree = use_memo(move || {
        let event = custom_event.read();
        if let Some(e) = event.as_ref() {
            build_thread_tree(comments.read().clone(), &e.id)
        } else {
            Vec::new()
        }
    });
    let author_display = use_memo(move || {
        let event = custom_event.read();
        if let Some(e) = event.as_ref() {
            let pubkey = e.pubkey.to_hex();
            author_metadata
                .read()
                .as_ref()
                .and_then(crate::stores::profiles::display_name_or_name)
                .unwrap_or_else(|| truncate_pubkey(&pubkey))
        } else {
            String::new()
        }
    });
    let author_picture = use_memo(move || {
        author_metadata
            .read()
            .as_ref()
            .and_then(|m| m.picture.clone())
            .map(|u| u.to_string())
    });
    let timestamp = use_memo(move || {
        let event = custom_event.read();
        if let Some(e) = event.as_ref() {
            let ts = e.created_at.as_secs();
            chrono::DateTime::from_timestamp(ts as i64, 0)
                .map(|dt| dt.format("%B %d, %Y").to_string())
                .unwrap_or_else(|| "Unknown date".to_string())
        } else {
            String::new()
        }
    });
    if *loading.read() {
        return rsx! {
            div { class: "min-h-screen",
                div { class: "p-4", ClientInitializing {} }
            }
        };
    }
    if let Some(err) = error.read().as_ref() {
        return rsx! {
            div { class: "min-h-screen p-4",
                div { class: "max-w-4xl mx-auto",
                    div { class: "p-6 bg-destructive/10 border border-destructive rounded-lg text-center",
                        h2 { class: "text-xl font-semibold mb-2 text-destructive",
                            "Error Loading Specification"
                        }
                        p { class: "text-muted-foreground mb-4", "{err}" }
                        Link {
                            to: Route::NipsHome {},
                            class: "px-4 py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition",
                            "← Back to Docs"
                        }
                    }
                }
            }
        };
    }
    rsx! {
        div { class: "min-h-screen",
            div { class: "sticky top-0 z-20 bg-background/80 backdrop-blur-sm border-b border-border",
                div { class: "px-4 py-3 flex items-center gap-4",
                    Link {
                        to: Route::NipsHome {},
                        class: "p-2 rounded-lg hover:bg-accent transition",
                        "← Back"
                    }
                    h1 { class: "text-lg font-bold truncate flex-1", "{nip_title}" }
                    button {
                        class: "p-2 rounded-lg hover:bg-accent transition",
                        onclick: move |_| show_share_modal.set(true),
                        crate::components::icons::ShareIcon { class: "w-5 h-5" }
                    }
                }
            }
            div { class: "max-w-4xl mx-auto p-4",
                if *is_custom.read() {
                    div { class: "flex items-center gap-4 mb-6 pb-6 border-b border-border",
                        if let Some(pic) = author_picture().as_ref() {
                            img {
                                src: "{pic}",
                                alt: "{author_display}",
                                class: "w-12 h-12 rounded-full object-cover",
                            }
                        } else {
                            div { class: "w-12 h-12 rounded-full bg-primary/20 flex items-center justify-center text-xl font-medium",
                                "{author_display().chars().next().unwrap_or('?').to_uppercase()}"
                            }
                        }
                        div { class: "flex-1",
                            p { class: "font-medium", "{author_display}" }
                            p { class: "text-sm text-muted-foreground", "{timestamp}" }
                        }
                        span { class: "px-3 py-1 rounded-full bg-primary/10 text-primary text-sm font-medium",
                            "Custom NIP"
                        }
                    }
                    if !related_kinds.read().is_empty() {
                        div { class: "flex flex-wrap gap-2 mb-6",
                            span { class: "text-sm text-muted-foreground mr-2", "Defines kinds:" }
                            for kind in related_kinds.read().iter() {
                                span { class: "px-2 py-1 rounded bg-muted text-muted-foreground font-mono text-sm",
                                    "{kind}"
                                }
                            }
                        }
                    }
                }
                if let Some(content) = nip_content.read().as_ref() {
                    div { class: "mb-8",
                        ArticleContent { content: content.clone(), spec_source: *spec_source.read() }
                    }
                }
                if *is_custom.read() {
                    div { class: "flex items-center gap-4 py-4 border-t border-b border-border mb-8",
                        button {
                            class: format!(
                                "flex items-center gap-2 px-4 py-2 rounded-lg transition {}",
                                if *is_liked.read() { "text-red-500 bg-red-500/10" } else { "hover:bg-accent" },
                            ),
                            disabled: !has_signer || *is_liking.read(),
                            onclick: handle_like,
                            crate::components::icons::HeartIcon { class: "w-5 h-5", filled: *is_liked.read() }
                            span { "{like_count}" }
                        }
                        button {
                            class: "flex items-center gap-2 px-4 py-2 rounded-lg hover:bg-accent transition",
                            onclick: move |_| {
                                let current = *show_comment_composer.read();
                                show_comment_composer.set(!current);
                            },
                            crate::components::icons::MessageCircleIcon { class: "w-5 h-5" }
                            span { "{comments.read().len()}" }
                        }
                        button {
                            class: "flex items-center gap-2 px-4 py-2 rounded-lg hover:bg-accent transition",
                            onclick: move |_| show_share_modal.set(true),
                            crate::components::icons::ShareIcon { class: "w-5 h-5" }
                            span { "Share" }
                        }
                    }
                    if *show_comment_composer.read() && has_signer {
                        if let Some(event) = custom_event.read().clone() {
                            div { class: "mb-6",
                                ReplyComposer {
                                    target: event,
                                    root_event: None,
                                    on_close: move |_| show_comment_composer.set(false),
                                    on_success: move |_| show_comment_composer.set(false),
                                }
                            }
                        }
                    }
                    if !comments.read().is_empty() || *loading_comments.read() {
                        div { class: "mt-8",
                            h3 { class: "text-lg font-semibold mb-4",
                                "Comments ({comments.read().len()})"
                            }
                            if *loading_comments.read() {
                                div { class: "text-center py-4 text-muted-foreground",
                                    "Loading comments..."
                                }
                            } else {
                                div { class: "space-y-4",
                                    for node in comment_tree().iter() {
                                        ThreadedComment {
                                            key: "{node.event.id}",
                                            node: node.clone(),
                                            depth: 0,
                                            cached_muted_posts: cached_muted_posts.read().clone(),
                                            cached_blocked_users: cached_blocked_users.read().clone(),
                                            cached_muted_words: cached_muted_words.read().clone(),
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                if !*is_custom.read() {
                    {
                        let upstream_url = nip_upstream_url.read().clone();
                        let kind = nip_kind.read().clone();
                        let has_notes = nip_content.read().is_some();
                        rsx! {
                            // Kinds chips (registry specs like NKBIPs may carry kind metadata).
                            if let Some(k) = kind.as_ref() {
                                div { class: "flex flex-wrap gap-2 mb-6",
                                    span { class: "text-sm text-muted-foreground mr-2",
                                        "Defines:"
                                    }
                                    span { class: "px-2 py-1 rounded bg-muted text-muted-foreground font-mono text-sm",
                                        "{k}"
                                    }
                                }
                            }
                            // Stub shown when no rich implementation notes are embedded yet.
                            if !has_notes {
                                div { class: "mt-4 p-6 rounded-lg border border-dashed border-border text-center",
                                    p { class: "text-muted-foreground",
                                        "Full implementation notes for nostr.blue are coming soon."
                                    }
                                }
                            }
                            // Upstream spec link.
                            if let Some(url) = upstream_url.as_ref() {
                                div { class: "mt-8 pt-8 border-t border-border text-center text-sm text-muted-foreground",
                                    p {
                                        "Read the canonical specification "
                                        a {
                                            href: "{url}",
                                            target: "_blank",
                                            rel: "noopener noreferrer",
                                            class: "text-primary hover:underline",
                                            "upstream"
                                        }
                                        "."
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if *show_share_modal.read() {
                if let Some(event) = custom_event.read().clone() {
                    ShareModal {
                        target: ShareTarget::event(
                            &event,
                            Some(format!(
                                "{}/{}",
                                crate::stores::ui::settings_store::get_canonical_external_origin(),
                                nip_id_for_render
                            )),
                        ),
                        on_close: move |_| show_share_modal.set(false),
                    }
                }
            }
        }
    }
}
