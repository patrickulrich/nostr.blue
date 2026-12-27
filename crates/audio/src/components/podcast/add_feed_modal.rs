//! Add Podcast Feed Modal
//!
//! Flexible subscription modal supporting:
//! 1. Podcast Index lookup (`https` and `http` scheme fallback)
//! 2. Podcast Index `add/byfeedurl` submission when unlisted
//! 3. Direct RSS feed parsing (`podcast_rss::fetch_podcast_feed`) fallback —
//!    so unlisted feeds and signed-out sessions still preview and subscribe cleanly!

use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::{icons, Modal};
use crate::services::{podcast_index, podcast_rss};
use crate::stores::{nostr_client, podcast_subscription};
use dioxus::prelude::*;

#[component]
pub fn PodcastAddFeedModal(
    /// Handler to close the modal
    on_close: EventHandler<()>,
    /// Handler called when feed is successfully added (passes feed URL)
    on_added: EventHandler<String>,
) -> Element {
    let open = use_signal(|| true);
    let mut feed_input = use_signal(String::new);
    let mut preview = use_signal(|| None::<PodcastPreview>);
    let mut is_fetching = use_signal(|| false);
    let mut is_saving = use_signal(|| false);
    let mut error_msg = use_signal(|| None::<String>);
    let mut status_note = use_signal(|| None::<String>);
    let mut trigger_preview = use_signal(|| 0u32);

    use_effect(move || {
        let trigger = *trigger_preview.read();
        let raw = feed_input.read().trim().to_string();
        if trigger == 0 || raw.is_empty() {
            return;
        }
        let is_url = raw.starts_with("http://") || raw.starts_with("https://");
        let has_signer = nostr_client::has_signer();
        if !is_url && !has_signer {
            error_msg.set(Some(
                "Enter a full RSS feed URL (https://...) or sign in to look up by Podcast GUID."
                    .to_string(),
            ));
            return;
        }
        is_fetching.set(true);
        error_msg.set(None);
        status_note.set(None);
        preview.set(None);
        spawn(async move {
            match resolve_feed_preview(&raw, has_signer).await {
                Ok((p, note)) => {
                    preview.set(Some(p));
                    status_note.set(note);
                }
                Err(e) => {
                    error_msg.set(Some(e));
                }
            }
            is_fetching.set(false);
        });
    });

    let mut do_preview = move || {
        let raw = feed_input.read().trim().to_string();
        if raw.is_empty() {
            error_msg.set(Some("Please enter a feed URL or Podcast GUID".to_string()));
            return;
        }
        trigger_preview.set(trigger_preview() + 1);
    };

    let handle_subscribe = move |_| {
        let Some(preview_data) = preview.read().clone() else {
            return;
        };
        let podcast_guid = preview_data.podcast_guid.clone();
        let podcast_id = preview_data.podcast_id;
        let url = preview_data.feed_url.clone();
        let title = preview_data.title.clone();
        let image = preview_data.image.clone();
        is_saving.set(true);
        error_msg.set(None);
        spawn(async move {
            if nostr_client::has_signer() {
                match podcast_subscription::add_rss_subscription(
                    &podcast_guid,
                    podcast_id,
                    Some(&url),
                )
                .await
                {
                    Ok(()) => {
                        podcast_subscription::update_subscription_metadata(
                            &podcast_guid,
                            Some(&title),
                            image.as_deref(),
                            Some(&url),
                        );
                        is_saving.set(false);
                        on_added.call(url);
                    }
                    Err(e) => {
                        error_msg.set(Some(format!("Failed to subscribe: {e}")));
                        is_saving.set(false);
                    }
                }
            } else {
                // Signed-out local session subscription.
                let mut sub = podcast_subscription::PodcastSubscription::from_rss(
                    podcast_guid,
                    podcast_id,
                    Some(url.clone()),
                );
                sub.title = Some(title);
                sub.image = image;
                podcast_subscription::PODCAST_SUBS
                    .write()
                    .subscriptions
                    .push(sub);
                is_saving.set(false);
                on_added.call(url);
            }
        });
    };

    let handle_keydown = move |e: Event<KeyboardData>| {
        if e.key() == Key::Enter && !*is_fetching.read() {
            do_preview();
        }
    };

    rsx! {
        Modal {
            open: open,
            size: ModalSize::Md,
            class: "rounded-xl overflow-hidden".to_string(),
            on_close: Some(EventHandler::new(move |_| {
                on_close.call(());
            })),
            div { class: "p-4 border-b border-border",
                div { class: "flex items-center justify-between",
                    DialogTitle { class: "text-lg font-bold", "Add Podcast Feed" }
                    button {
                        r#type: "button",
                        class: "p-2 hover:bg-accent rounded-lg transition",
                        onclick: move |_| on_close.call(()),
                        icons::XMarkAlt3Icon { class: "w-5 h-5".to_string() }
                    }
                }
            }
            div { class: "p-4 space-y-4",
                div {
                    label { class: "block text-sm font-medium mb-1.5", "RSS Feed URL or Podcast GUID" }
                    div { class: "flex gap-2",
                        input {
                            class: "flex-1 px-3 py-2 bg-muted rounded-lg border border-border focus:outline-hidden focus:ring-2 focus:ring-primary text-sm",
                            r#type: "text",
                            placeholder: "https://example.com/feed.xml or podcast GUID",
                            value: "{feed_input}",
                            oninput: move |e| feed_input.set(e.value()),
                            onkeydown: handle_keydown,
                            disabled: *is_fetching.read() || *is_saving.read(),
                        }
                        button {
                            r#type: "button",
                            class: "px-4 py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition disabled:opacity-50 text-sm font-medium",
                            onclick: move |_| do_preview(),
                            disabled: *is_fetching.read() || *is_saving.read() || feed_input.read().trim().is_empty(),
                            if *is_fetching.read() {
                                "Loading..."
                            } else {
                                "Preview"
                            }
                        }
                    }
                }
                if let Some(note) = status_note.read().as_ref() {
                    div { class: "p-2.5 bg-muted/60 text-muted-foreground rounded-lg text-xs",
                        "{note}"
                    }
                }
                if let Some(err) = error_msg.read().as_ref() {
                    div { class: "p-3 bg-destructive/10 text-destructive rounded-lg text-sm",
                        "{err}"
                    }
                }
                if let Some(ref podcast) = *preview.read() {
                    div { class: "border border-border rounded-lg overflow-hidden",
                        div { class: "flex gap-3 p-3",
                            div { class: "w-16 h-16 rounded-lg overflow-hidden bg-muted shrink-0",
                                if let Some(ref img) = podcast.image {
                                    img {
                                        src: "{img}",
                                        alt: "{podcast.title}",
                                        class: "w-full h-full object-cover",
                                        referrerpolicy: "no-referrer",
                                    }
                                } else {
                                    div { class: "w-full h-full flex items-center justify-center text-muted-foreground",
                                        icons::PodcastIcon { class: "w-8 h-8" }
                                    }
                                }
                            }
                            div { class: "flex-1 min-w-0",
                                h3 { class: "font-semibold truncate", "{podcast.title}" }
                                if let Some(ref author) = podcast.author {
                                    p { class: "text-sm text-muted-foreground truncate",
                                        "{author}"
                                    }
                                }
                                div { class: "flex flex-wrap items-center gap-1.5 mt-1",
                                    if podcast.has_v4v {
                                        span { class: "px-1.5 py-0.5 text-xs font-medium bg-amber-500/20 text-amber-600 dark:text-amber-400 rounded",
                                            "V4V"
                                        }
                                    }
                                    if let Some(ep_count) = podcast.episode_count {
                                        span { class: "px-1.5 py-0.5 text-xs bg-muted text-muted-foreground rounded",
                                            "{ep_count} episodes"
                                        }
                                    }
                                }
                            }
                        }
                        if let Some(ref desc) = podcast.description {
                            div { class: "px-3 pb-3",
                                p { class: "text-sm text-muted-foreground line-clamp-2",
                                    "{desc}"
                                }
                            }
                        }
                    }
                }
            }
            if preview.read().is_some() {
                div { class: "p-4 border-t border-border bg-muted/30",
                    div { class: "flex gap-3 justify-end",
                        button {
                            r#type: "button",
                            class: "px-4 py-2 rounded-lg hover:bg-accent transition text-sm",
                            onclick: move |_| on_close.call(()),
                            "Cancel"
                        }
                        button {
                            r#type: "button",
                            class: "px-4 py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition disabled:opacity-50 text-sm font-medium",
                            onclick: handle_subscribe,
                            disabled: *is_saving.read(),
                            if *is_saving.read() {
                                "Subscribing..."
                            } else if nostr_client::has_signer() {
                                "Subscribe"
                            } else {
                                "Add Locally"
                            }
                        }
                    }
                }
            }
        }
    }
}

async fn resolve_feed_preview(
    input: &str,
    has_signer: bool,
) -> Result<(PodcastPreview, Option<String>), String> {
    let is_url = input.starts_with("http://") || input.starts_with("https://");

    // 1. Podcast Index GUID lookup (when non-URL input and signed in).
    if !is_url {
        let feed = podcast_index::get_podcast_by_guid(input)
            .await
            .map_err(|e| format!("Podcast GUID lookup failed: {e}"))?;
        let guid = feed
            .podcast_guid
            .clone()
            .unwrap_or_else(|| input.to_string());
        return Ok((
            PodcastPreview {
                podcast_guid: guid,
                podcast_id: Some(feed.id),
                title: feed.title.clone(),
                description: feed.description.clone(),
                image: feed.get_image().map(String::from),
                author: feed.author.clone(),
                has_v4v: feed.has_v4v(),
                episode_count: feed.episode_count.map(|c| c as usize),
                feed_url: feed.url,
            },
            None,
        ));
    }

    // 2. Podcast Index URL lookup (https/http swap + add_feed_by_url) when signed in.
    if has_signer {
        let mut pi_feed = podcast_index::get_podcast_by_url(input).await.ok();
        if pi_feed.is_none()
            && let Some(alt) = swap_scheme(input)
        {
            pi_feed = podcast_index::get_podcast_by_url(&alt).await.ok();
        }
        if pi_feed.is_none() && podcast_index::add_feed_by_url(input).await.is_ok() {
            pi_feed = podcast_index::get_podcast_by_url(input).await.ok();
        }
        if let Some(feed) = pi_feed {
            let guid = feed
                .podcast_guid
                .clone()
                .unwrap_or_else(|| crate::stores::downloads::identity::normalize_feed_url(input));
            return Ok((
                PodcastPreview {
                    podcast_guid: guid,
                    podcast_id: Some(feed.id),
                    title: feed.title.clone(),
                    description: feed.description.clone(),
                    image: feed.get_image().map(String::from),
                    author: feed.author.clone(),
                    has_v4v: feed.has_v4v(),
                    episode_count: feed.episode_count.map(|c| c as usize),
                    feed_url: if feed.url.is_empty() {
                        input.to_string()
                    } else {
                        feed.url
                    },
                },
                None,
            ));
        }
    }

    // 3. Direct RSS feed fetch fallback (works unlisted & signed out!).
    let rss = podcast_rss::fetch_podcast_feed(input)
        .await
        .map_err(|e| format!("Could not load RSS feed directly: {e}"))?;
    let guid = if !rss.guid.trim().is_empty() {
        rss.guid
    } else {
        crate::stores::downloads::identity::normalize_feed_url(input)
    };
    let note = Some(
        "Loaded directly from the RSS feed (not yet indexed in Podcast Index).".to_string(),
    );
    Ok((
        PodcastPreview {
            podcast_guid: guid,
            podcast_id: None,
            title: rss.title,
            description: rss.description,
            image: rss.image,
            author: rss.author,
            has_v4v: rss.value.is_some(),
            episode_count: Some(rss.episodes.len()),
            feed_url: input.to_string(),
        },
        note,
    ))
}

fn swap_scheme(url: &str) -> Option<String> {
    if let Some(rest) = url.strip_prefix("https://") {
        Some(format!("http://{rest}"))
    } else {
        url.strip_prefix("http://").map(|rest| format!("https://{rest}"))
    }
}

#[derive(Clone, Debug)]
struct PodcastPreview {
    podcast_guid: String,
    podcast_id: Option<u64>,
    title: String,
    description: Option<String>,
    image: Option<String>,
    author: Option<String>,
    has_v4v: bool,
    episode_count: Option<usize>,
    feed_url: String,
}
