use crate::hooks::use_stale_guard;
use crate::stores::ui::settings_store::{self, AppSettingsStoreExt, LinkPreviewPolicy};
use crate::utils::url_metadata;
use dioxus::prelude::*;

fn preview_auto_allowed(policy: LinkPreviewPolicy, author_pubkey: Option<&str>) -> bool {
    match policy {
        LinkPreviewPolicy::Always => true,
        LinkPreviewPolicy::Never => false,
        LinkPreviewPolicy::FollowsOnly => author_pubkey
            .is_some_and(crate::stores::nostr_client::is_following_cached),
    }
}

fn lookup_allowed_cached_metadata(
    url: &str,
    should_fetch: bool,
    policy: LinkPreviewPolicy,
) -> Option<url_metadata::UrlMetadata> {
    if !should_fetch || policy == LinkPreviewPolicy::Never {
        return None;
    }
    url_metadata::get_cached_url_metadata(url)
        .filter(|m| m.title.is_some() || m.description.is_some() || m.image.is_some())
}

#[derive(Debug, PartialEq, Eq)]
enum LinkPreviewDisplay {
    Hidden,
    ManualLoadButton,
    Card,
}

fn decide_preview_display(
    has_metadata: bool,
    should_fetch: bool,
    policy: LinkPreviewPolicy,
    url_matches: bool,
) -> LinkPreviewDisplay {
    if policy == LinkPreviewPolicy::Never {
        return LinkPreviewDisplay::Hidden;
    }
    if has_metadata && should_fetch && url_matches {
        return LinkPreviewDisplay::Card;
    }
    if !should_fetch {
        return LinkPreviewDisplay::ManualLoadButton;
    }
    LinkPreviewDisplay::Hidden
}

#[derive(Props, Clone, PartialEq)]
pub struct LinkPreviewProps {
    pub url: String,
    #[props(default)]
    pub class: Option<String>,
    /// Optional author pubkey (hex). Used when `LinkPreviewPolicy::FollowsOnly`
    /// is active so links from strangers require an explicit click to load.
    #[props(default)]
    pub author_pubkey: Option<String>,
}

#[component]
pub fn LinkPreview(props: LinkPreviewProps) -> Element {
    let mut metadata = use_signal(|| None::<url_metadata::UrlMetadata>);
    let mut fetching = use_signal(|| false);
    let mut manually_allowed = use_signal(|| false);
    let mut last_url = use_signal(|| props.url.clone());
    let fetch_guard = use_stale_guard();

    let policy = *settings_store::SETTINGS
        .resolve()
        .link_preview_policy()
        .read();
    let auto_allowed = preview_auto_allowed(policy, props.author_pubkey.as_deref());
    let url_key = props.url.clone();
    let url_matches = *last_url.read() == url_key;
    let effective_manually_allowed =
        *manually_allowed.read() && url_matches && policy != LinkPreviewPolicy::Never;
    let should_fetch = auto_allowed || effective_manually_allowed;

    use_effect(use_reactive!(|(url_key, should_fetch, policy)| {
        let url_changed = *last_url.peek() != url_key;
        if url_changed {
            last_url.set(url_key.clone());
            manually_allowed.set(false);
            metadata.set(None);
            fetching.set(false);
            fetch_guard.bump();
        }

        if !should_fetch || policy == LinkPreviewPolicy::Never {
            fetch_guard.bump();
            if metadata.peek().is_some() {
                metadata.set(None);
            }
            if *fetching.peek() {
                fetching.set(false);
            }
            return;
        }

        if let Some(cached) = lookup_allowed_cached_metadata(&url_key, should_fetch, policy) {
            fetch_guard.bump();
            metadata.set(Some(cached));
            fetching.set(false);
            return;
        }

        if *fetching.peek() {
            return;
        }
        let stamp = fetch_guard.bump();
        fetching.set(true);
        let url = url_key.clone();
        spawn(async move {
            let fetched = url_metadata::fetch_url_metadata(url)
                .await
                .ok()
                .filter(|meta| {
                    meta.title.is_some() || meta.description.is_some() || meta.image.is_some()
                });
            if !fetch_guard.is_stale(stamp) {
                if let Some(meta) = fetched {
                    metadata.set(Some(meta));
                }
                fetching.set(false);
            }
        });
    }));

    let meta_val = metadata.read();
    let display = decide_preview_display(meta_val.is_some(), should_fetch, policy, url_matches);
    let meta = match (display, &*meta_val) {
        (LinkPreviewDisplay::Card, Some(m)) => m,
        (LinkPreviewDisplay::ManualLoadButton, _) => {
            let extra_class = props.class.clone().unwrap_or_default();
            let preview_domain = props
                .url
                .strip_prefix("https://")
                .or_else(|| props.url.strip_prefix("http://"))
                .unwrap_or(&props.url)
                .split('/')
                .next()
                .unwrap_or(&props.url)
                .to_string();
            return rsx! {
                button {
                    r#type: "button",
                    class: "mt-2 inline-flex items-center gap-1.5 px-2.5 py-1 text-xs rounded-md border border-border bg-muted/40 hover:bg-muted text-muted-foreground hover:text-foreground transition {extra_class}",
                    onclick: move |e: MouseEvent| {
                        e.stop_propagation();
                        manually_allowed.set(true);
                    },
                    "Load link preview ({preview_domain})"
                }
            };
        }
        _ => return rsx! {},
    };

    let domain = meta
        .url
        .strip_prefix("https://")
        .or_else(|| meta.url.strip_prefix("http://"))
        .unwrap_or(&meta.url)
        .split('/')
        .next()
        .unwrap_or(&meta.url)
        .to_string();

    let extra_class = props.class.clone().unwrap_or_default();
    let container_class = format!(
        "block mt-2 rounded-lg border border-border overflow-hidden bg-muted/30 hover:bg-muted/60 transition no-underline {extra_class}"
    );

    rsx! {
        a {
            href: "{meta.url}",
            target: "_blank",
            rel: "noopener noreferrer",
            class: "{container_class}",
            onclick: move |e: MouseEvent| e.stop_propagation(),
            if let Some(img) = &meta.image {
                div {
                    class: "w-full max-h-[200px] overflow-hidden border-b border-border",
                    img {
                        src: "{img}",
                        alt: meta.title.as_deref().unwrap_or(""),
                        loading: "lazy",
                        class: "w-full h-full object-cover",
                    }
                }
            }
            div {
                class: "p-3 space-y-1",
                if let Some(title) = &meta.title {
                    h4 { class: "text-sm font-semibold text-foreground line-clamp-2 leading-snug", "{title}" }
                }
                if let Some(desc) = &meta.description {
                    p { class: "text-xs text-muted-foreground line-clamp-2 leading-relaxed", "{desc}" }
                }
                div {
                    class: "flex items-center gap-1.5 text-xs text-muted-foreground/70 pt-0.5",
                    svg {
                        "aria-hidden": "true",
                        class: "h-3 w-3 shrink-0",
                        xmlns: "http://www.w3.org/2000/svg",
                        view_box: "0 0 24 24",
                        fill: "none",
                        stroke: "currentColor",
                        stroke_width: "2",
                        stroke_linecap: "round",
                        stroke_linejoin: "round",
                        path { d: "M10 13a5 5 0 0 0 7.54.54l3-3a5 5 0 0 0-7.07-7.07l-1.72 1.71" }
                        path { d: "M14 11a5 5 0 0 0-7.54-.54l-3 3a5 5 0 0 0 7.07 7.07l1.71-1.71" }
                    }
                    span { class: "truncate", "{domain}" }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_enforced_before_cache_lookup_and_render() {
        let url = "https://tracker.example/link-preview-policy-test";
        url_metadata::cache_url_metadata(
            url,
            &url_metadata::UrlMetadata {
                title: Some("Tracked Page".to_string()),
                description: Some("Desc".to_string()),
                image: Some("https://tracker.example/og.png".to_string()),
                site_name: None,
                url: url.to_string(),
            },
        );

        // LinkPreviewPolicy::Never must never read the cache or render a card/<img>.
        assert!(lookup_allowed_cached_metadata(url, false, LinkPreviewPolicy::Never).is_none());
        assert!(lookup_allowed_cached_metadata(url, true, LinkPreviewPolicy::Never).is_none());
        assert_eq!(
            decide_preview_display(true, false, LinkPreviewPolicy::Never, true),
            LinkPreviewDisplay::Hidden
        );
        assert_eq!(
            decide_preview_display(true, true, LinkPreviewPolicy::Never, true),
            LinkPreviewDisplay::Hidden
        );

        // LinkPreviewPolicy::FollowsOnly for an unfollowed author (should_fetch == false)
        // must not read the cache and must render only the manual load button.
        assert!(
            lookup_allowed_cached_metadata(url, false, LinkPreviewPolicy::FollowsOnly).is_none()
        );
        assert_eq!(
            decide_preview_display(true, false, LinkPreviewPolicy::FollowsOnly, true),
            LinkPreviewDisplay::ManualLoadButton
        );

        // Once explicitly allowed (or policy Always), cached metadata is served and rendered.
        assert!(
            lookup_allowed_cached_metadata(url, true, LinkPreviewPolicy::FollowsOnly).is_some()
        );
        assert_eq!(
            decide_preview_display(true, true, LinkPreviewPolicy::FollowsOnly, true),
            LinkPreviewDisplay::Card
        );

        // Changing props.url (url_matches == false) hides stale metadata immediately.
        assert_eq!(
            decide_preview_display(true, true, LinkPreviewPolicy::Always, false),
            LinkPreviewDisplay::Hidden
        );

        url_metadata::clear_url_metadata_cache();
        assert!(url_metadata::get_cached_url_metadata(url).is_none());
    }
}
