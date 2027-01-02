//! Topic Post Card Component
//! Reddit-style post card with vote column on left, content on right
use crate::components::HiddenPostBanner;
use crate::components::SensitiveGuard;
use crate::components::UserAvatar;
use crate::components::topic::{TopicBadge, TopicPostMenu, VoteColumn};
use crate::components::{LinkPreview, RichContent, ZapModal};
use crate::hooks::use_content_filter;
use crate::stores::profiles::get_cached_profile_tracked;
use crate::stores::topic_store::{TopicPost, TopicThreadSummary, VoteCounts};
use crate::utils::format::format_relative_time_or;
use crate::utils::nip36;
use dioxus::prelude::*;
use std::collections::HashSet;
use std::rc::Rc;
#[cfg(feature = "web")]
use dioxus::web::WebEventExt;


/// Reddit-style topic post card
#[component]
pub fn TopicPostCard(
    post: TopicPost,
    #[props(default)] vote_counts: Option<VoteCounts>,
    #[props(default)] summary: Option<TopicThreadSummary>,
    #[props(default = false)] show_topic_badge: bool,
    #[props(default = None)] cached_muted_posts: Option<Rc<HashSet<String>>>,
    #[props(default = None)] cached_blocked_users: Option<Rc<HashSet<String>>>,
    #[props(default = None)] cached_muted_words: Option<Rc<HashSet<String>>>,
    #[props(default = false)] is_pinned: bool,
    #[props(default = None)] creator_pubkey: Option<String>,
    #[props(default)] current_pins: Vec<String>,
    #[props(default)] on_pin_toggle: Option<EventHandler<()>>,
) -> Element {
    let mut show_zap_modal = use_signal(|| false);

    let content_filter = use_content_filter(
        post.id.clone(),
        post.pubkey.clone(),
        post.content.clone(),
        post.event
            .tags
            .iter()
            .filter(|tag| tag.kind() == "t")
            .filter_map(|tag| tag.content().map(|s| s.to_string()))
            .collect(),
        cached_muted_posts.clone(),
        cached_blocked_users.clone(),
        cached_muted_words.clone(),
    );

    let is_hidden = content_filter.hidden();

    let profile = get_cached_profile_tracked(&post.pubkey);
    let has_named_profile = profile
        .as_ref()
        .and_then(|p| p.resolved_name())
        .is_some();
    let (anon_label, anon_tone) =
        nostrblue_protocol::topics::compute_tripcode_badge(&post.pubkey, &post.id);
    let short_id = nostrblue_protocol::topics::short_post_id(&post.id);
    let author_name = profile
        .as_ref()
        .and_then(|p| p.resolved_name())
        .unwrap_or_else(|| anon_label.clone());
    let author_picture = profile.as_ref().and_then(|p| p.picture.clone());
    let has_lightning = profile
        .as_ref()
        .and_then(|p| p.lud16.as_ref().or(p.lud06.as_ref()))
        .is_some();
    let lud16 = profile.as_ref().and_then(|p| p.lud16.clone());
    let lud06 = profile.as_ref().and_then(|p| p.lud06.clone());
    let time_ago = format_relative_time_or(post.created_at, "just now");
    let counts = vote_counts.unwrap_or_default();
    let topic_for_link = post.topic.clone();
    let post_nevent_for_link = crate::utils::nips::nip19_urls::note_route_id(&post.id, Some(&post.pubkey));
    let topic_for_key = post.topic.clone();
    let post_nevent_for_key = crate::utils::nips::nip19_urls::note_route_id(&post.id, Some(&post.pubkey));
    let post_for_vote = post.clone();
    let post_for_menu = post.clone();
    let topic_for_menu = post.topic.clone();
    let author_name_for_zap = author_name.clone();
    let pubkey_for_zap = post.pubkey.clone();

    rsx! {
        div {
            class: "flex gap-3 bg-card border border-border rounded-lg p-4 hover:bg-accent/50 transition",
            if is_hidden {
                if let Some(reason) = content_filter.hidden_reason() {
                    HiddenPostBanner {
                        reason,
                        class: "flex items-center gap-3 w-full py-2".to_string(),
                        on_show: move |_| content_filter.show_anyway(),
                    }
                }
            } else {
            // Vote column
            VoteColumn {
                post: post_for_vote,
                vote_counts: counts,
            }
            // Content
            div {
                class: "flex-1 min-w-0",
                // Header: pinned badge + topic badge + author + time + zap + menu
                div {
                    class: "flex items-center justify-between gap-2 text-sm text-muted-foreground mb-1",
                    div {
                        class: "flex items-center gap-2 flex-wrap",
                        if is_pinned {
                            span {
                                class: "text-xs bg-primary/10 text-primary px-1.5 py-0.5 rounded",
                                "Pinned"
                            }
                        }
                        if show_topic_badge {
                            TopicBadge { topic: post.topic.clone() }
                        }
                        Link {
                            to: crate::route_paths::address(&(crate::utils::nips::nip19_urls::profile_route_id(&post.pubkey))),
                            class: "flex items-center gap-1.5 hover:text-foreground transition",
                            if has_named_profile {
                                UserAvatar {
                                    picture: author_picture.clone(),
                                    name: author_name.clone(),
                                    class: "w-5 h-5 rounded-full".to_string(),
                                    alt: author_name.clone(),
                                }
                                span { class: "font-medium", "{author_name}" }
                            } else {
                                span { class: "px-2 py-0.5 rounded-full text-[11px] font-mono font-semibold border {anon_tone}",
                                    "{anon_label}"
                                }
                            }
                        }
                        span { class: "font-mono text-[11px] text-primary/80", ">>{short_id}" }
                        if post.wire_kind == nostrblue_protocol::topics::KIND_NIP7D_THREAD {
                            span { class: "px-1.5 py-0.5 rounded-full text-[10px] font-mono bg-muted text-muted-foreground",
                                "NIP-7D"
                            }
                        }
                        if post.pow_bits >= nostrblue_protocol::topics::DEFAULT_ANON_POW_BITS {
                            span { class: "px-1.5 py-0.5 rounded-full text-[10px] font-mono bg-amber-500/10 text-amber-600 dark:text-amber-400",
                                "{post.pow_bits}b PoW"
                            }
                        }
                        span { "\u{00B7}" }
                        span { "{time_ago}" }
                    }
                    div {
                        class: "flex items-center gap-1",
                        if has_lightning {
                            button {
                                class: "p-1 rounded hover:bg-yellow-500/10 hover:text-yellow-500 transition",
                                onclick: move |e: MouseEvent| {
                                    e.stop_propagation();
                                    show_zap_modal.set(true);
                                },
                                crate::components::icons::ZapFilledIcon { class: "w-4 h-4".to_string() }
                            }
                        }
                        TopicPostMenu {
                            post: post_for_menu,
                            topic: topic_for_menu,
                            creator_pubkey: creator_pubkey.clone(),
                            is_pinned,
                            current_pins: current_pins.clone(),
                            on_pin_toggle: on_pin_toggle,
                        }
                    }
                }
                // Post content
                div {
                    class: "block cursor-pointer",
                    "data-post-card-root": "true",
                    "data-card-root": "true",
                    role: "link",
                    tabindex: "0",
                    onkeydown: move |evt: KeyboardEvent| {
                        let activate = matches!(evt.key(), Key::Enter);
                        if !activate { return; }
                        #[cfg(feature = "web")]
                        {
                            if crate::platform::dom::target_matches(
                                evt.data.as_web_event().as_ref(),
                                crate::platform::dom::CONTROL_IN_CARD_SELECTOR,
                            ) {
                                return;
                            }
                        }
                        evt.prevent_default();
                        navigator().push(crate::route_paths::topic_post_detail(&(topic_for_key.clone()), &(post_nevent_for_key.clone())));
                    },
                    onclick: move |_evt| {
                        #[cfg(feature = "web")]
                        {
                            if crate::platform::dom::target_matches(
                                _evt.data.as_web_event().as_ref(),
                                crate::platform::dom::CONTROL_IN_CARD_SELECTOR,
                            ) {
                                return;
                            }
                        }
                        navigator().push(crate::route_paths::topic_post_detail(&(topic_for_link.clone()), &(post_nevent_for_link.clone())));
                    },
                    if let Some(ref subj) = post.subject {
                        h3 { class: "text-base font-bold text-foreground mb-1", "{subj}" }
                    }
                    div {
                        class: "prose prose-sm max-w-none text-foreground",
                        {
                            let content_warning = nip36::get_content_warning(&post.event.tags);
                            rsx! {
                                SensitiveGuard {
                                    reason: content_warning,

                                    RichContent {
                                        content: post.content.clone(),
                                        tags: post.event.tags.to_vec(),
                                        interactive_media: true,
                                    }

                                }
                            }
                        }
                    }
                    {
                        let first_url = extract_first_link(&post.content);
                        first_url.map(|url| rsx! { LinkPreview { url } })
                    }
                    if let Some(ref sum) = summary {
                        div { class: "flex items-center gap-3 mt-2 pt-2 border-t border-border/50 text-[11px] font-mono text-muted-foreground",
                            span { "Replies: {sum.reply_count}" }
                            if sum.image_count > 0 {
                                span { "Images: {sum.image_count}" }
                            }
                        }
                    }
                }
            }
            }
        }
        if *show_zap_modal.read() {
            ZapModal {
                recipient_pubkey: pubkey_for_zap,
                recipient_name: author_name_for_zap,
                lud16,
                lud06,
                event_id: Some(post.id.clone()),
                on_close: move |_| show_zap_modal.set(false),
            }
        }
    }
}

fn extract_first_link(content: &str) -> Option<String> {
    let lower = content.to_ascii_lowercase();
    let start = lower.find("http://").or_else(|| lower.find("https://"))?;
    let rest = content.get(start..)?;
    let end = rest
        .find(|c: char| c.is_whitespace() || c == '<' || c == '>' || c == '"')
        .unwrap_or(rest.len());
    let url = rest[..end].trim_end_matches([')', ']', '.']).to_string();
    let url_lower = url.to_ascii_lowercase();
    if url_lower.contains("youtube.com")
        || url_lower.contains("youtu.be")
        || url_lower.contains("spotify.com")
        || url_lower.contains("twitter.com")
        || url_lower.contains("x.com")
        || url_lower.contains("twitch.tv")
        || url_lower.contains("soundcloud.com")
        || url_lower.contains("rumble.com")
        || url_lower.contains("nostr.blue")
    {
        return None;
    }
    Some(url)
}

#[cfg(test)]
mod tests {
    use super::extract_first_link;

    #[test]
    fn extract_first_link_handles_multibyte_case_expanding_unicode() {
        // U+0130 ('İ') expands from 2 bytes to 3 bytes under Unicode to_lowercase().
        let text = "İstanbul https://example.com/post";
        assert_eq!(
            extract_first_link(text).as_deref(),
            Some("https://example.com/post")
        );
    }
}
