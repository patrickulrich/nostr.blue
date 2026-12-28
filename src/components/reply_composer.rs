use crate::components::toast::show_queued_toast;
use crate::components::{ComposerBody, DraftDiscardModal, RichContent};
use crate::hooks::use_composer_editor::{use_composer_editor, restore_draft_or_empty, ComposerConfig};
use crate::hooks::{calculate_multi_hash, use_unsaved_changes};
use crate::stores::nostr_client::HAS_SIGNER;
use crate::stores::relay;
use crate::utils::custom_emoji::build_custom_emoji_tags;
use crate::utils::mention_extractor::{create_mention_tags, extract_mentioned_pubkeys};
use crate::utils::thread_tree::{invalidate_thread_tree_cache, resolve_thread_root_id};
use crate::utils::truncate_pubkey;
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostr_sdk::prelude::*;
use nostr::event::Event as NostrEvent;
use std::time::Duration;
use crate::components::Modal;
use crate::components::modal::DialogTitle;
use crate::components::modal::ModalAnchor;
use crate::components::modal::ModalSize;

fn get_relay_hint_for_event(target: &NostrEvent) -> String {
    if let Some(hint) = relay::hint_index::hints_for_event(&target.id)
        .into_iter()
        .next()
    {
        return hint;
    }
    if let Some(hint) = relay::hint_index::hints_for_pubkey(&target.pubkey)
        .into_iter()
        .next()
    {
        return hint;
    }
    for tag in target.tags.iter() {
        let slice = tag.as_slice();
        if slice.len() >= 3 && slice[0] == "e" && !slice[2].is_empty() {
            return slice[2].clone();
        }
    }
    relay::nip65::get_write_relays()
        .first()
        .cloned()
        .unwrap_or_default()
}

fn hint_for_event_id(id: &EventId) -> Option<RelayUrl> {
    relay::hint_index::hints_for_event(id)
        .into_iter()
        .find_map(|u| RelayUrl::parse(&u).ok())
}

fn p_tag_with_hint(pk: PublicKey) -> Tag {
    if let Some(hint) = relay::hint_index::hints_for_pubkey(&pk)
        .into_iter()
        .find(|u| !u.trim().is_empty())
    {
        Tag::custom("p", vec![pk.to_hex(), hint])
    } else {
        Tag::public_key(pk)
    }
}

/// Extract an existing NIP-10 root `e` tag's relay hint and author pubkey hint
/// when replying to a reply whose caller did not supply `root_event`.
fn find_root_e_tag_hints(
    tags: &nostr::event::Tags,
    root_id: EventId,
) -> (Option<RelayUrl>, Option<PublicKey>) {
    use nostr::nips::nip10::Nip10Tag;
    for tag in tags.iter() {
        if let Ok(Nip10Tag::Event {
            id,
            relay_hint,
            public_key,
            ..
        }) = Nip10Tag::try_from(tag)
            && id == root_id {
                return (relay_hint, public_key);
            }
    }
    (None, None)
}

/// Build the NIP-10 (kind 1) or NIP-22 (kind 1111) reply `EventBuilder` with
/// compliant thread root/parent markers, propagated `p` tags, `@mention` `p`
/// tags, and NIP-18 `q` quote tags.
pub(crate) fn build_reply_event_builder(
    content_owned: String,
    target_event: &NostrEvent,
    root: Option<&NostrEvent>,
    relay_url: Option<RelayUrl>,
) -> EventBuilder {
    use std::collections::HashSet;

    let mentioned_pubkeys = extract_mentioned_pubkeys(&content_owned);
    let mention_tags = create_mention_tags(&mentioned_pubkeys);
    let quote_tags = crate::stores::nostr_client::extract_quote_tags(&content_owned);

    if target_event.kind == Kind::TextNote {
        // Determine NIP-10 root vs reply tags:
        // - Direct reply to root: single `e` tag with `marker = "root"`
        // - Nested reply: `root` + `reply` `e` tags
        let mut tags: Vec<Tag> = Vec::new();
        if let Some(root_ev) = root {
            let mut reply_builder = TextNoteReplyBuilder::new(&content_owned, target_event)
                .root(root_ev);
            if let Some(ref url) = relay_url {
                reply_builder = reply_builder.relay_hint(url.clone());
            }
            let base = reply_builder.into_event_builder();
            tags.extend(base.tags);
        } else if let Some(existing_root_id) = resolve_thread_root_id(target_event)
            .filter(|id| *id != target_event.id)
        {
            // Target is itself a reply and caller didn't pass `root_event`:
            // preserve the thread root with `marker = "root"` and point
            // `marker = "reply"` at `target_event`, resolving distinct hints per target.
            let (root_hint, root_pk) = find_root_e_tag_hints(&target_event.tags, existing_root_id);
            let resolved_root_hint = root_hint
                .or_else(|| hint_for_event_id(&existing_root_id))
                .or_else(|| relay_url.clone());
            let resolved_parent_hint =
                hint_for_event_id(&target_event.id).or_else(|| relay_url.clone());
            tags.push(Tag::from(nostr::nips::nip10::Nip10Tag::Event {
                id: existing_root_id,
                relay_hint: resolved_root_hint,
                marker: Some(nostr::nips::nip10::Marker::Root),
                public_key: root_pk,
            }));
            tags.push(Tag::from(nostr::nips::nip10::Nip10Tag::Event {
                id: target_event.id,
                relay_hint: resolved_parent_hint,
                marker: Some(nostr::nips::nip10::Marker::Reply),
                public_key: Some(target_event.pubkey),
            }));
            tags.push(p_tag_with_hint(target_event.pubkey));
            if let Some(pk) = root_pk {
                tags.push(p_tag_with_hint(pk));
            }
        } else {
            // Direct reply to a root text note: passing `.root(target_event)`
            // makes `TextNoteReplyBuilder` emit `marker = "root"`.
            let mut reply_builder = TextNoteReplyBuilder::new(&content_owned, target_event)
                .root(target_event);
            if let Some(ref url) = relay_url {
                reply_builder = reply_builder.relay_hint(url.clone());
            }
            let base = reply_builder.into_event_builder();
            tags.extend(base.tags);
        }

        // Propagate parent/root thread `p` tags (NIP-10) with relay hints, plus @mentions and `q` tags.
        for pk in target_event.tags.public_keys() {
            tags.push(p_tag_with_hint(pk));
        }
        if let Some(root_ev) = root {
            for pk in root_ev.tags.public_keys() {
                tags.push(p_tag_with_hint(pk));
            }
        }
        // NIP-22 requires preserving standalone uppercase `P` root-author tags on
        // depth-2+ replies (workaround for `nostr::nips::nip22::extract_root`
        // dropping `P` when `E` lacks a slot-4 pubkey).
        if root.is_none()
            && target_event.kind == Kind::Comment
            && !tags.iter().any(|t| t.kind() == "P")
        {
            for tag in target_event.tags.iter() {
                if tag.kind() == "P" {
                    tags.push(tag.clone());
                }
            }
        }

        tags.extend(mention_tags);
        tags.extend(quote_tags);

        // Deduplicate `p` tags while preserving order.
        let mut seen_pubkeys: HashSet<String> = HashSet::new();
        tags.retain(|tag| {
            if tag.kind() == "p"
                && let Some(pk) = tag.content() {
                    return seen_pubkeys.insert(pk.to_string());
                }
            true
        });

        EventBuilder::new(Kind::TextNote, content_owned).tags(tags)
    } else {
        // NIP-22 comment: uppercase tags (`E`/`A`/`I`, `K`, `P`) always point
        // to the root scope; lowercase tags (`e`/`a`/`i`, `k`, `p`) always
        // point to the direct parent (`target_event`).
        use nostr::nips::nip22::{CommentTarget, Nip22Tag};
        use std::borrow::Cow;

        fn apply_hint<'a>(
            t: CommentTarget<'a>,
            relay_url: Option<&RelayUrl>,
        ) -> CommentTarget<'a> {
            match relay_url {
                Some(url) => t.relay_hint(Cow::Owned(url.clone())),
                None => t,
            }
        }

        let parent_target = apply_hint(CommentTarget::from(target_event), relay_url.as_ref());
        // For depth-2+ replies on addressable events where `root` was not passed explicitly,
        // `nostr::nips::nip22::extract_root` checks `E` before `A` and drops `A`.
        // Extract uppercase `A` (Coordinate) first AND carry forward any uppercase `E` tag so
        // both `A` and `E` survive depth 2+.
        let mut inherited_upper_e: Option<Tag> = None;
        let root_target: CommentTarget<'_> = if let Some(root_ev) = root {
            apply_hint(CommentTarget::from(root_ev), relay_url.as_ref())
        } else if target_event.kind == Kind::Comment {
            let upper_coord = target_event.tags.iter().find_map(|t| {
                match Nip22Tag::try_from(t) {
                    Ok(Nip22Tag::Coordinate {
                        coordinate,
                        relay_hint,
                        uppercase: true,
                    }) => Some((coordinate, relay_hint)),
                    _ => None,
                }
            });
            inherited_upper_e = target_event.tags.iter().find_map(|t| {
                match Nip22Tag::try_from(t) {
                    Ok(Nip22Tag::Event {
                        uppercase: true, ..
                    }) => Some(t.clone()),
                    _ => None,
                }
            });
            if let Some((coord, hint)) = upper_coord {
                CommentTarget::coordinate(Cow::Owned(coord), hint.map(Cow::Owned))
            } else {
                nostr::nips::nip22::extract_root(target_event)
                    .unwrap_or_else(|| apply_hint(CommentTarget::from(target_event), relay_url.as_ref()))
            }
        } else {
            apply_hint(CommentTarget::from(target_event), relay_url.as_ref())
        };

        let mut tags = CommentBuilder::new(&content_owned, parent_target)
            .root(root_target)
            .into_event_builder()
            .tags;

        // NIP-22 requires both `A` and `E` when the root is an addressable
        // event (and both `a` and `e` when the parent is an addressable event).
        let effective_root = root.unwrap_or(target_event);
        if effective_root.coordinate().is_some()
            && !tags.iter().any(|t| t.kind() == "E")
        {
            tags.push(Tag::from(Nip22Tag::Event {
                id: effective_root.id,
                relay_hint: relay_url.clone(),
                public_key: Some(effective_root.pubkey),
                uppercase: true,
            }));
        } else if let Some(upper_e_tag) = inherited_upper_e
            && !tags.iter().any(|t| t.kind() == "E")
        {
            tags.push(upper_e_tag);
        }
        if target_event.coordinate().is_some()
            && !tags.iter().any(|t| t.kind() == "e")
        {
            tags.push(Tag::from(Nip22Tag::Event {
                id: target_event.id,
                relay_hint: relay_url.clone(),
                public_key: Some(target_event.pubkey),
                uppercase: false,
            }));
        }

        // NIP-22 requires preserving standalone uppercase `P` root-author tags on
        // depth-2+ replies (workaround for `nostr::nips::nip22::extract_root`
        // dropping `P` when `E` lacks a slot-4 pubkey).
        if root.is_none()
            && target_event.kind == Kind::Comment
            && !tags.iter().any(|t| t.kind() == "P")
        {
            for tag in target_event.tags.iter() {
                if tag.kind() == "P" {
                    tags.push(tag.clone());
                }
            }
        }

        tags.extend(mention_tags);
        tags.extend(quote_tags);

        // Deduplicate lowercase `p` tags while preserving uppercase `P` root tags.
        let mut seen_lower_p: HashSet<String> = HashSet::new();
        tags.retain(|tag| {
            if tag.kind() == "p"
                && let Some(pk) = tag.content() {
                    return seen_lower_p.insert(pk.to_string());
                }
            true
        });

        EventBuilder::new(Kind::Comment, content_owned).tags(tags)
    }
}

#[component]
pub fn ReplyComposer(
    target: NostrEvent,
    #[props(default = None)] root_event: Option<NostrEvent>,
    on_close: EventHandler<()>,
    on_success: EventHandler<NostrEvent>,
) -> Element {
    let open = use_signal(|| true);
    let has_signer = *HAS_SIGNER.read();
    let mut show_discard = use_signal(|| false);
    let toast = consume_toast();

    let is_note = target.kind == Kind::TextNote;
    let draft_ctx = format!(
        "{}_{}",
        if is_note { "reply" } else { "comment" },
        target.id.to_hex()
    );
    let (initial_content, initial_mentions) = restore_draft_or_empty(&draft_ctx);

    let editor = use_composer_editor(ComposerConfig {
        draft_context: Some(draft_ctx.clone()),
        initial_content,
        initial_mentions,
    });
    let content_hash = use_memo(move || {
        let body = editor.content.read();
        let cw = editor.sensitive_reason.read();
        calculate_multi_hash(&[&body, &cw])
    });
    let unsaved = use_unsaved_changes(content_hash);

    let mut thread_participants = Vec::new();
    thread_participants.push(target.pubkey);
    for pk in target.tags.public_keys() {
        if !thread_participants.contains(&pk) {
            thread_participants.push(pk);
        }
    }

    let publish_label = if is_note {
        "Reply".to_string()
    } else {
        "Comment".to_string()
    };
    let header_title = if is_note {
        "Reply".to_string()
    } else if root_event.is_some() {
        "Reply to Comment".to_string()
    } else {
        "Add Comment".to_string()
    };
    let placeholder = if is_note || root_event.is_some() {
        "Write your reply...".to_string()
    } else {
        "Write your comment...".to_string()
    };

    let short_author = truncate_pubkey(&target.pubkey.to_hex());
    let reply_content = target.content.clone();
    let reply_tags: Vec<_> = target.tags.iter().cloned().collect();

    let draft_ctx_for_publish = draft_ctx.clone();
    let handle_publish = move |_| {
        // Wire format: pretty @Name labels become nostr:nprofile URIs.
        let content_value = editor.materialized_content();
        if content_value.is_empty() || *editor.is_over_limit.read() {
            return;
        }
        let mut is_publishing = editor.is_publishing;
        is_publishing.set(true);

        let target_event = target.clone();
        let root = root_event.clone();
        let content_for_publish = content_value.clone();
        let ctx_for_clear = draft_ctx_for_publish.clone();
        let toast_api = toast;

        spawn(async move {
            let content_owned = content_for_publish;
            let emoji_tags = build_custom_emoji_tags(&content_owned);
            // NIP-92 imeta attachments (registry consumed here; only URLs
            // present in the reply content are attached). Computed before
            // the builders below, one of which takes the content by value.
            let imeta_raw = crate::stores::media::imeta::take_imeta_tags_for(&content_owned);
            let hint = get_relay_hint_for_event(&target_event);
            let relay_url = if hint.is_empty() {
                None
            } else {
                RelayUrl::parse(&hint).ok()
            };
            let event_builder = build_reply_event_builder(
                content_owned,
                &target_event,
                root.as_ref(),
                relay_url,
            );
            let event_builder = event_builder.tags(emoji_tags);
        let event_builder = if imeta_raw.is_empty() {
            event_builder
        } else {
            event_builder.tags(crate::stores::media::imeta::to_nostr_tags(imeta_raw))
        };
            let event_builder = if *editor.is_sensitive.read() {
                let reason = editor.sensitive_reason.read().clone();
                let cw_tag = nostr::event::Tag::custom(
                    "content-warning",
                    if reason.is_empty() { None } else { Some(reason) },
                );
                event_builder.tag(cw_tag)
            } else {
                event_builder
            };
            let event_builder = if *editor.is_protected.read() {
                event_builder.tag(nostr::event::Tag::protected())
            } else {
                event_builder
            };
            let signed_event = match crate::stores::publish_queue::signing::sign_event_builder(
                event_builder,
            )
            .await
            {
                Ok(e) => e,
                Err(e) => {
                    log::error!("Failed to sign event: {}", e);
                    toast_api.error(
                        "Failed to publish".to_string(),
                        ToastOptions::new()
                            .description(e)
                            .duration(Duration::from_secs(3)),
                    );
                    is_publishing.set(false);
                    return;
                }
            };

            let event_id = signed_event.id.to_hex();
            crate::stores::publish_queue::enqueue(
                signed_event.clone(),
                crate::stores::publish_queue::types::QueueEventType::Note,
                None,
                std::collections::HashMap::new(),
            ).await;
            log::info!("Enqueued reply: {}", event_id);
            show_queued_toast(toast_api, "Reply");

            if let Some(ref r) = root {
                invalidate_thread_tree_cache(&r.id);
            } else {
                invalidate_thread_tree_cache(&target_event.id);
            }
            editor.clear();
            unsaved.reset();
            if let Some(pk) = crate::stores::auth_store::get_pubkey() {
                crate::stores::note_draft_store::clear_note_draft(&pk, &ctx_for_clear);
            }
            on_success.call(signed_event);

            is_publishing.set(false);
        });
    };

    let mut try_close = move || {
        if !editor.content.read().is_empty() {
            show_discard.set(true);
        } else {
            on_close.call(());
        }
    };

    let ctx_for_discard = draft_ctx.clone();

    rsx! {
        Modal {
            open: open,
            anchor: ModalAnchor::Top,
            size: ModalSize::Xl,
            class: "bg-background".to_string(),
            on_close: Some(EventHandler::new(move |_| {
                try_close();
            })),
            div { class: "flex items-center justify-between p-4 border-b border-border",
                DialogTitle { class: "text-xl font-bold", "{header_title}" }
                button {
                    class: "text-muted-foreground hover:text-foreground transition",
                    onclick: move |_| try_close(),
                    crate::components::icons::XMarkAlt2Icon { class: "w-6 h-6".to_string() }
                }
            }
            if is_note {
                div { class: "p-4 bg-muted border-b border-border",
                    div { class: "text-sm text-muted-foreground mb-2",
                        "Replying to @{short_author}"
                    }
                    div { class: "text-sm text-foreground line-clamp-3 overflow-hidden",
                        RichContent {
                            content: reply_content.clone(),
                            tags: reply_tags.clone(),
                        }
                    }
                }
            }
            if !has_signer {
                div { class: "text-center py-8 text-muted-foreground p-4",
                    p { "Sign in to reply" }
                }
            } else {
                div { class: "p-4",
                    ComposerBody {
                        editor,
                        placeholder,
                        textarea_rows: 6,
                        publish_label,
                        on_publish: handle_publish,
                        on_cancel: move |_| try_close(),
                        thread_participants: Some(thread_participants.clone()),
                    }
                }
            }
        }
        if *show_discard.read() {
            DraftDiscardModal {
                on_save: {
                    let ctx = ctx_for_discard.clone();
                    move |_| {
                        editor.clear();
                        show_discard.set(false);
                        on_close.call(());
                        let _ = ctx;
                    }
                },
                on_discard: {
                    let ctx = ctx_for_discard.clone();
                    move |_| {
                        editor.clear();
                        editor.clear_draft();
                        show_discard.set(false);
                        on_close.call(());
                        let _ = ctx;
                    }
                },
                on_continue: move |_| {
                    show_discard.set(false);
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;
    use nostr::nips::nip10::{Marker, Nip10Tag};
    use nostr::nips::nip19::ToBech32;

    #[test]
    fn nip10_direct_reply_marks_root_and_propagates_p_and_q() {
        let author = Keys::generate();
        let mentioned = Keys::generate();
        let existing_p = Keys::generate();
        let quoted_id = EventId::from_byte_array([0x42; 32]);
        let root_note = EventBuilder::new(Kind::TextNote, "root note")
            .tag(Tag::public_key(existing_p.public_key()))
            .finalize(&author)
            .unwrap();

        let body = format!(
            "hello nostr:{} see nostr:{}",
            mentioned.public_key().to_bech32().unwrap(),
            quoted_id.to_bech32().unwrap()
        );
        let built = build_reply_event_builder(body, &root_note, None, None)
            .finalize(&Keys::generate())
            .unwrap();

        assert_eq!(built.kind, Kind::TextNote);
        let e_tags: Vec<_> = built
            .tags
            .iter()
            .filter_map(|t| Nip10Tag::try_from(t).ok())
            .collect();
        assert_eq!(e_tags.len(), 1);
        match &e_tags[0] {
            Nip10Tag::Event { id, marker, .. } => {
                assert_eq!(*id, root_note.id);
                assert_eq!(*marker, Some(Marker::Root));
            }
        }
        let p_hexes: Vec<String> = built
            .tags
            .public_keys()
            .map(|pk| pk.to_hex())
            .collect();
        assert!(p_hexes.contains(&author.public_key().to_hex()));
        assert!(p_hexes.contains(&existing_p.public_key().to_hex()));
        assert!(p_hexes.contains(&mentioned.public_key().to_hex()));
        assert!(built.tags.iter().any(|t| t.kind() == "q"));
    }

    #[test]
    fn nip22_nested_comment_sets_uppercase_root_and_lowercase_parent() {
        let article_author = Keys::generate();
        let comment_author = Keys::generate();
        let reply_author = Keys::generate();

        let article = EventBuilder::new(Kind::LongFormTextNote, "article body")
            .tag(Tag::identifier("my-slug"))
            .finalize(&article_author)
            .unwrap();
        let parent_comment = build_reply_event_builder(
            "top-level comment".to_string(),
            &article,
            None,
            None,
        )
        .finalize(&comment_author)
        .unwrap();

        // Top-level comment on addressable article must carry A, E, a, e.
        assert!(parent_comment.tags.iter().any(|t| t.kind() == "A"));
        assert!(parent_comment.tags.iter().any(|t| t.kind() == "E"));
        assert!(parent_comment.tags.iter().any(|t| t.kind() == "a"));
        assert!(parent_comment.tags.iter().any(|t| t.kind() == "e"));

        // Nested reply to `parent_comment` with `root = Some(&article)`:
        // uppercase A/E/P must point to `article`, lowercase e/p to `parent_comment`.
        let nested = build_reply_event_builder(
            "nested reply".to_string(),
            &parent_comment,
            Some(&article),
            None,
        )
        .finalize(&reply_author)
        .unwrap();

        assert_eq!(nested.kind, Kind::Comment);
        let upper_e = nested
            .tags
            .iter()
            .find(|t| t.kind() == "E")
            .and_then(|t| t.content());
        let lower_e = nested
            .tags
            .iter()
            .find(|t| t.kind() == "e")
            .and_then(|t| t.content());
        assert_eq!(upper_e, Some(article.id.to_hex().as_str()));
        assert_eq!(lower_e, Some(parent_comment.id.to_hex().as_str()));
    }

    #[test]
    fn nip22_depth2_comment_without_explicit_root_preserves_both_a_and_e() {
        let article_author = Keys::generate();
        let comment_author = Keys::generate();
        let reply_author = Keys::generate();

        let article = EventBuilder::new(Kind::LongFormTextNote, "article body")
            .tag(Tag::identifier("depth2-slug"))
            .finalize(&article_author)
            .unwrap();
        let parent_comment = build_reply_event_builder(
            "top-level comment".to_string(),
            &article,
            None,
            None,
        )
        .finalize(&comment_author)
        .unwrap();

        // Depth-2 reply when caller passes `root = None` (e.g. replying from notification or feed).
        let depth2 = build_reply_event_builder(
            "depth-2 reply".to_string(),
            &parent_comment,
            None,
            None,
        )
        .finalize(&reply_author)
        .unwrap();

        assert_eq!(depth2.kind, Kind::Comment);
        let expected_coord = format!("30023:{}:depth2-slug", article_author.public_key().to_hex());
        let upper_a = depth2
            .tags
            .iter()
            .find(|t| t.kind() == "A")
            .and_then(|t| t.content());
        let upper_e = depth2
            .tags
            .iter()
            .find(|t| t.kind() == "E")
            .and_then(|t| t.content());
        let lower_e = depth2
            .tags
            .iter()
            .find(|t| t.kind() == "e")
            .and_then(|t| t.content());
        assert_eq!(upper_a, Some(expected_coord.as_str()));
        assert_eq!(upper_e, Some(article.id.to_hex().as_str()));
        assert_eq!(lower_e, Some(parent_comment.id.to_hex().as_str()));
    }
}
