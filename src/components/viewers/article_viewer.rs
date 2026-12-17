use crate::components::viewers::ViewerHeader;
use crate::components::{icons::*, ArticleContent, ClientInitializing, ReplyComposer, ThreadedComment, ZapModal};
use crate::hooks::{use_mute_block_cache, use_relay_subscription};
use crate::routes::Route;
use crate::stores::bookmarks;
use crate::stores::nostr_client;
use crate::utils::article_meta::{
    calculate_read_time, get_hashtags, get_image, get_published_at, get_summary, get_title,
};
use crate::utils::{build_thread_tree, format_relative_time_or, truncate_pubkey};
use dioxus::prelude::*;
use nostr_sdk::prelude::*;
use nostr::event::Event as NostrEvent;
use std::time::Duration;
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::components::{ShareModal, ShareTarget};
#[component]
pub fn ArticleViewer(naddr: String) -> Element {
    let mut article = use_signal(|| None::<NostrEvent>);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let mut author_metadata = use_signal(|| None::<nostr::nips::nip01::Metadata>);
    let mut comments = use_signal(Vec::<NostrEvent>::new);
    let mut loading_comments = use_signal(|| false);
    let mut show_comment_composer = use_signal(|| false);
    let mut show_share_modal = use_signal(|| false);
    let mut show_zap_modal = use_signal(|| false);
    let mut is_liking = use_signal(|| false);
    let mut is_liked = use_signal(|| false);
    let mut like_count = use_signal(|| 0usize);
    let load_generation = use_stale_guard();
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let (cached_muted_posts, cached_blocked_users, cached_muted_words) = use_mute_block_cache();

    use_effect(use_reactive!(|naddr| {
        let naddr_str = naddr.clone();
        let generation = load_generation.bump();

        article.set(None);
        loading.set(true);
        error.set(None);
        author_metadata.set(None);
        comments.set(Vec::new());
        loading_comments.set(false);
        is_liked.set(false);
        like_count.set(0);

        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            log::info!("Waiting for client initialization before loading article...");
            return;
        }

        let lg = load_generation;
        spawn(async move {
            match crate::utils::nips::nip19::parse_naddr(&naddr_str) {
                Ok(parsed) => {
                    let author_pubkey_for_meta = parsed.pubkey.clone();
                    match nostr_client::fetch_event_by_coordinate_with_relays(
                        parsed.kind,
                        parsed.pubkey.clone(),
                        parsed.identifier,
                        parsed.relay_hints,
                    )
                    .await
                    {
                        Ok(Some(event)) => {
                            if lg.current() != generation {
                                return;
                            }
                            article.set(Some(event.clone()));
                            loading.set(false);

                            let lg2 = lg;
                            let gen2 = generation;
                            let event_for_meta = event.clone();
                            let author_pk = author_pubkey_for_meta.clone();
                            spawn(async move {
                                use crate::utils::profile_prefetch;
                                profile_prefetch::prefetch_event_authors(&[event_for_meta]).await;
                                if lg2.current() != gen2 {
                                    return;
                                }
                                if let Some(profile) =
                                    crate::stores::profiles::get_cached_profile_tracked(&author_pk)
                                {
                                    let mut metadata = nostr::nips::nip01::Metadata::new();
                                    if let Some(name) = profile.name {
                                        metadata = metadata.name(name);
                                    }
                                    if let Some(display_name) = profile.display_name {
                                        metadata = metadata.display_name(display_name);
                                    }
                                    if let Some(about) = profile.about {
                                        metadata = metadata.about(about);
                                    }
                                    if let Some(picture) = profile.picture
                                        && let Ok(url) = nostr::types::url::Url::parse(&picture) {
                                            metadata = metadata.picture(url);
                                        }
                                    author_metadata.set(Some(metadata));
                                }
                            });

                            let event_id = event.id;
                            let article_coord = event.coordinate().map(|c| c.to_string());
                            let lg3 = lg;
                            let gen3 = generation;
                            spawn(async move {
                                loading_comments.set(true);
                                let mut filters = vec![
                                    Filter::new().kind(Kind::Comment).event(event_id).limit(500),
                                    Filter::new()
                                        .kind(Kind::Comment)
                                        .custom_tag(
                                            nostr::filter::SingleLetterTag::UPPERCASE_E,
                                            event_id.to_hex(),
                                        )
                                        .limit(500),
                                ];
                                if let Some(ref coord) = article_coord {
                                    filters.push(
                                        Filter::new()
                                            .kind(Kind::Comment)
                                            .custom_tag(
                                                nostr::filter::SingleLetterTag::UPPERCASE_A,
                                                coord.clone(),
                                            )
                                            .limit(500),
                                    );
                                    filters.push(
                                        Filter::new()
                                            .kind(Kind::Comment)
                                            .custom_tag(
                                                nostr::filter::SingleLetterTag::LOWERCASE_A,
                                                coord.clone(),
                                            )
                                            .limit(500),
                                    );
                                }
                                let futs = filters.into_iter().map(|f| {
                                    nostr_client::fetch_events_aggregated(
                                        f,
                                        Duration::from_secs(10),
                                    )
                                });
                                let results = futures::future::join_all(futs).await;
                                if lg3.current() != gen3 {
                                    return;
                                }
                                let mut seen = std::collections::HashSet::new();
                                let mut comment_events = Vec::new();
                                let mut any_ok = false;
                                for res in results {
                                    match res {
                                        Ok(evts) => {
                                            any_ok = true;
                                            for ev in evts {
                                                if seen.insert(ev.id) {
                                                    comment_events.push(ev);
                                                }
                                            }
                                        }
                                        Err(e) => {
                                            log::warn!("Comment filter fetch failed: {}", e);
                                        }
                                    }
                                }
                                if any_ok {
                                    comment_events.sort_by_key(|a| a.created_at);
                                    log::info!(
                                        "Loaded {} NIP-22 comments",
                                        comment_events.len()
                                    );
                                    comments.set(comment_events);
                                }
                                loading_comments.set(false);
                            });

                            let event_id = event.id;
                            let current_user_pubkey = crate::stores::signer::SIGNER_INFO
                                .read()
                                .as_ref()
                                .map(|info| info.public_key.clone());
                            let lg4 = lg;
                            let gen4 = generation;
                            spawn(async move {
                                let filter = Filter::new()
                                    .kind(Kind::Reaction)
                                    .event(event_id)
                                    .limit(500);
                                match nostr_client::fetch_events_aggregated(
                                    filter,
                                    Duration::from_secs(10),
                                )
                                .await
                                {
                                    Ok(reaction_events) => {
                                        if lg4.current() != gen4 {
                                            return;
                                        }
                                        let mut likes = 0;
                                        let mut user_has_liked = false;
                                        for reaction in &reaction_events {
                                            if reaction.content != "-" {
                                                likes += 1;
                                            }
                                            if let Some(ref user_pk) = current_user_pubkey
                                                && reaction.pubkey.to_hex() == *user_pk
                                                    && reaction.content != "-"
                                                {
                                                    user_has_liked = true;
                                                }
                                        }
                                        like_count.set(likes);
                                        is_liked.set(user_has_liked);
                                        log::info!(
                                            "Loaded {} reactions for article, user has liked: {}",
                                            likes,
                                            user_has_liked
                                        );
                                    }
                                    Err(e) => {
                                        log::error!("Failed to fetch reactions: {}", e);
                                    }
                                }
                            });
                        }
                        Ok(None) => {
                            if lg.current() != generation {
                                return;
                            }
                            error.set(Some("Article not found".to_string()));
                            loading.set(false);
                        }
                        Err(e) => {
                            if lg.current() != generation {
                                return;
                            }
                            error.set(Some(e));
                            loading.set(false);
                        }
                    }
                }
                Err(e) => {
                    if lg.current() != generation {
                        return;
                    }
                    error.set(Some(e));
                    loading.set(false);
                }
            }
        });
    }));

    {
        let article_id = article.read().as_ref().map(|e| e.id);
        let comment_since = crate::hooks::use_pinned_since(article_id);
        let comment_filter = article_id.map(|id| {
            Filter::new()
                .kind(Kind::Comment)
                .event(id)
                .since(comment_since)
                .limit(0)
        });
        use_relay_subscription(comment_filter, move |event: &nostr::event::Event| {
            let already_exists = comments.read().iter().any(|e| e.id == event.id);
            if !already_exists {
                log::info!(
                    "New comment received via streaming: {}",
                    event.id.to_hex()
                );
                comments.write().push(event.clone());
            }
        });
    }

    rsx! {
        div { class: "min-h-screen",
            ViewerHeader {
                back_to: Some(Route::Articles {}),
                back_label: "Back to Articles".to_string(),
            }
            div { class: "max-w-4xl mx-auto px-4 py-8",
                if !*nostr_client::CLIENT_INITIALIZED.read()
                    || (*loading.read() && article.read().is_none())
                {
                    ClientInitializing {}
                }
                if let Some(err) = error.read().as_ref() {
                    div { class: "text-center py-12",
                        div { class: "text-6xl mb-4", "❌" }
                        h3 { class: "text-xl font-semibold mb-2", "Error Loading Article" }
                        p { class: "text-muted-foreground mb-4", "{err}" }
                        Link {
                            to: Route::Articles {},
                            class: "px-4 py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 inline-block",
                            "Back to Articles"
                        }
                    }
                }
                if let Some(event) = article.read().as_ref().cloned() {
                    {
                        let title = get_title(&event);
                        let summary = get_summary(&event);
                        let image_url = get_image(&event);
                        let published_at = get_published_at(&event);
                        let hashtags = get_hashtags(&event);
                        let read_time = calculate_read_time(&event.content);
                        let author_pubkey = event.pubkey.to_hex();
                        let event_id = event.id.to_string();
                        let display_name = author_metadata
                            .read()
                            .as_ref()
                            .and_then(crate::stores::profiles::display_name_or_name)
                            .unwrap_or_else(|| truncate_pubkey(&author_pubkey));
                        let profile_picture = author_metadata
                            .read()
                            .as_ref()
                            .and_then(|m| m.picture.clone());
                        let avatar_letter = display_name
                            .chars()
                            .next()
                            .unwrap_or('?')
                            .to_uppercase()
                            .to_string();
                        let timestamp = format_relative_time_or(published_at, "Unknown");
                        rsx! {
                            article { class: "space-y-6",
                                h1 { class: "text-4xl md:text-5xl font-bold leading-tight", "{title}" }
                                if let Some(sum) = summary {
                                    p { class: "text-xl text-muted-foreground leading-relaxed", "{sum}" }
                                }
                                div { class: "flex items-center justify-between py-4 border-y border-border",
                                    Link {
                                        to: Route::Profile {
                                            pubkey: crate::utils::nips::nip19_urls::profile_route_id(&author_pubkey),
                                        },
                                        class: "flex items-center gap-3 hover:opacity-80 transition",
                                        div { class: "w-12 h-12 rounded-full overflow-hidden bg-muted flex items-center justify-center",
                                            if let Some(pic_url) = profile_picture {
                                                img {
                                                    src: "{pic_url}",
                                                    alt: "{display_name}",
                                                    class: "w-full h-full object-cover",
                                                }
                                            } else {
                                                span { class: "text-lg font-semibold text-muted-foreground", "{avatar_letter}" }
                                            }
                                        }
                                        div {
                                            div { class: "font-semibold", "{display_name}" }
                                            div { class: "text-sm text-muted-foreground", "{timestamp} · {read_time} min read" }
                                        }
                                    }
                                }
                                if !hashtags.is_empty() {
                                    div { class: "flex flex-wrap gap-2",
                                        for tag in hashtags.clone() {
                                            Link {
                                                to: Route::Hashtag { tag: tag.clone() },
                                                class: "px-3 py-1 text-sm rounded-full bg-primary/10 text-primary font-medium hover:bg-primary/20 transition",
                                                "#{tag}"
                                            }
                                        }
                                    }
                                }
                                if let Some(img_url) = image_url {
                                    div { class: "rounded-lg overflow-hidden",
                                        img { src: "{img_url}", alt: "{title}", class: "w-full h-auto" }
                                    }
                                }
                                ArticleContent { content: event.content.clone() }
                                div { class: "pt-8 border-t border-border",
                                    div { class: "flex items-center justify-center gap-4",
                                        {
                                            let event_id_like = event_id.clone();
                                            let author_pubkey_like = author_pubkey.clone();
                                            rsx! {
                                                button {
                                                    class: if *is_liked.read() { "flex items-center gap-2 px-4 py-2 rounded-lg bg-red-500/10 text-red-500 transition" } else { "flex items-center gap-2 px-4 py-2 rounded-lg hover:bg-accent transition" },
                                                    disabled: !has_signer || *is_liking.read() || *is_liked.read(),
                                                    onclick: move |_| {
                                                        if !has_signer || *is_liking.read() || *is_liked.read() {
                                                            return;
                                                        }
                                                        let event_id_clone = event_id_like.clone();
                                                        let author_pubkey_clone = author_pubkey_like.clone();
                                                        is_liking.set(true);
                                                        spawn(async move {
                                                            match crate::stores::nostr_client::publish_reaction(
                                                                    event_id_clone,
                                                                    author_pubkey_clone,
                                                                    "+".to_string(),
                                                                    None,
                                                                )
                                                                .await
                                                            {
                                                                Ok(reaction_id) => {
                                                                    log::info!("Liked article, reaction ID: {}", reaction_id);
                                                                    is_liked.set(true);
                                                                    let current_count = *like_count.read();
                                                                    like_count.set(current_count.saturating_add(1));
                                                                }
                                                                Err(e) => {
                                                                    log::error!("Failed to like article: {}", e);
                                                                }
                                                            }
                                                            is_liking.set(false);
                                                        });
                                                    },
                                                    HeartIcon { class: "w-5 h-5", filled: *is_liked.read() }
                                                    span {
                                                        if *is_liking.read() {
                                                            "..."
                                                        } else if *like_count.read() > 0 {
                                                            "{like_count.read()}"
                                                        } else {
                                                            "Like"
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                        button {
                                            class: "flex items-center gap-2 px-4 py-2 rounded-lg hover:bg-accent transition",
                                            onclick: move |_| {
                                                let event_id_clone = event_id.clone();
                                                spawn(async move {
                                                    if bookmarks::is_bookmarked(&event_id_clone) {
                                                        let _ = bookmarks::unbookmark_event(event_id_clone).await;
                                                    } else {
                                                        let _ = bookmarks::bookmark_event(event_id_clone).await;
                                                    }
                                                });
                                            },
                                            BookmarkIcon { class: "w-5 h-5" }
                                            span {
                                                if bookmarks::is_bookmarked(&event_id) {
                                                    "Bookmarked"
                                                } else {
                                                    "Bookmark"
                                                }
                                            }
                                        }
                                        button {
                                            class: "flex items-center gap-2 px-4 py-2 rounded-lg hover:bg-amber-500/10 hover:text-amber-500 transition",
                                            onclick: move |_| show_zap_modal.set(true),
                                            ZapIcon { class: "w-5 h-5".to_string(), filled: false }
                                            span { "Zap" }
                                        }
                                        button {
                                            class: "flex items-center gap-2 px-4 py-2 rounded-lg hover:bg-accent transition",
                                            onclick: move |_| show_share_modal.set(true),
                                            ShareIcon { class: "w-5 h-5" }
                                            span { "Share" }
                                        }
                                        crate::components::attestations::AttestationSummaryPill {
                                            assertion_ref: nostrblue_protocol::attestations::assertion_ref_for_event(&event),
                                            assertion_kind: event.kind.as_u16(),
                                            fetch_on_mount: true,
                                            show_empty_action: true,
                                        }
                                    }
                                }
                                div { class: "pt-8 mt-8 border-t border-border",
                                    div { class: "flex items-center justify-between mb-6",
                                        h3 { class: "text-2xl font-bold", "Comments" }
                                        button {
                                            class: "px-4 py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition flex items-center gap-2",
                                            onclick: move |_| show_comment_composer.set(true),
                                            MessageCircleIcon { class: "w-4 h-4".to_string(), filled: false }
                                            span { "Add Comment" }
                                        }
                                    }
                                    if *loading_comments.read() {
                                        div { class: "flex items-center justify-center py-10",
                                            div { class: "text-center",
                                                div { class: "animate-spin text-4xl mb-2", "⚡" }
                                                p { class: "text-muted-foreground", "Loading comments..." }
                                            }
                                        }
                                    } else {{
                                        let comment_vec = comments.read().clone();
                                        let thread_tree = build_thread_tree(comment_vec, &event.id);
                                        let article_event_id = event.id;
                                        if thread_tree.is_empty() {
                                            rsx! {
                                                div { class: "flex flex-col items-center justify-center py-10 px-4 text-center text-muted-foreground",
                                                    p { "No comments yet" }
                                                    p { class: "text-sm", "Be the first to comment!" }
                                                }
                                            }
                                        } else {
                                            rsx! {
                                                div { class: "divide-y divide-border",
                                                    for node in thread_tree {
                                                        ThreadedComment {
                                                            key: "{node.event.id}",
                                                            node: node.clone(),
                                                            depth: 0,
                                                            cached_muted_posts: cached_muted_posts.read().clone(),
                                                            cached_blocked_users: cached_blocked_users.read().clone(),
                                                            cached_muted_words: cached_muted_words.read().clone(),
                                                            on_reply: move |reply_event: NostrEvent| {
                                                                // Add the reply optimistically
                                                                // nostr-sdk excludes self-published events from ClientNotification::Event
                                                                let already_exists = comments.read().iter().any(|e| e.id == reply_event.id);
                                                                if !already_exists {
                                                                    log::info!("Adding comment reply optimistically: {}", reply_event.id.to_hex());
                                                                    comments.write().push(reply_event);
                                                                    crate::utils::thread_tree::invalidate_thread_tree_cache(&article_event_id);
                                                                }
                                                            },
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }}
                                }
                                if *show_comment_composer.read() {
                                    ReplyComposer {
                                        target: event.clone(),
                                        root_event: None,
                                        on_close: move |_| show_comment_composer.set(false),
                                        on_success: move |comment_event: NostrEvent| {
                                            show_comment_composer.set(false);
                                            // Add the comment optimistically
                                            // nostr-sdk excludes self-published events from ClientNotification::Event
                                            let already_exists = comments.read().iter().any(|e| e.id == comment_event.id);
                                            if !already_exists {
                                                log::info!("Adding comment optimistically: {}", comment_event.id.to_hex());
                                                comments.write().push(comment_event);
                                            }
                                        },
                                    }
                                }
                                if *show_zap_modal.read() {
                                    {
                                        let meta = author_metadata.read();
                                        let recipient_name = meta
                                            .as_ref()
                                            .and_then(|m| m.display_name.clone().or_else(|| m.name.clone()))
                                            .filter(|s| !s.trim().is_empty())
                                            .unwrap_or_else(|| truncate_pubkey(&author_pubkey));
                                        let lud16 = meta.as_ref().and_then(|m| m.lud16.clone());
                                        let lud06 = meta.as_ref().and_then(|m| m.lud06.clone());
                                        rsx! {
                                            ZapModal {
                                                recipient_pubkey: author_pubkey.clone(),
                                                recipient_name,
                                                lud16,
                                                lud06,
                                                event_id: Some(event_id.clone()),
                                                zap_splits: nostrblue_protocol::zap_splits::parse_zap_splits(event.tags.as_slice()),
                                                zapraiser_target_sats: nostrblue_protocol::zap_splits::parse_zapraiser_sats(event.tags.as_slice()),
                                                on_close: move |_| show_zap_modal.set(false),
                                            }
                                        }
                                    }
                                }
                                if *show_share_modal.read() {
                                    ShareModal {
                                        target: ShareTarget::event(&event.clone(), None),
                                        on_close: move |_| show_share_modal.set(false),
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

