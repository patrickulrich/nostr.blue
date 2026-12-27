//! Addressable-aware engagement bar, verified NIP-57 zaps summary, ZapRaiser goal,
//! and Top Zappers strip for `ArticleViewer`.

use nostrblue_protocol::CompactSortExt;
use crate::components::icons::{
    BookmarkIcon, LockIcon, MessageCircleIcon, QuoteIcon, ShareIcon, ZapIcon,
};
use crate::components::{PinSaveButton, ReactionButton, UserAvatar};
use crate::hooks::{use_author_metadata, use_reaction, use_stale_guard};
use crate::routes::Route;
use crate::services::aggregation::{
    allowed_zap_recipients, prime_zap_recipient_pubkeys, verified_zap_for_recipients,
    verified_zap_with_comment_for_coordinate,
};
use crate::stores::{bookmarks, nostr_client};
use crate::utils::article_meta::{get_coordinate, get_image, get_title};
use crate::utils::{format_sats_compact, is_valid_http_url, truncate_pubkey};
use dioxus::prelude::*;
use nostr_sdk::prelude::{Event as NostrEvent, EventId, Filter, Kind, SingleLetterTag};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedZapperEntry {
    pub sender_pubkey: Option<String>,
    pub total_sats: u64,
    pub comment: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ArticleZapSummary {
    pub total_sats: u64,
    pub zap_count: usize,
    pub top_zappers: Vec<VerifiedZapperEntry>,
}

/// Fetch & cryptographically verify NIP-57 zap receipts targeting an addressable
/// NIP-23 article via either `#a` coordinate OR `#e` event ID.
pub async fn fetch_verified_article_zaps(event: &NostrEvent) -> ArticleZapSummary {
    let coord = get_coordinate(event);
    let allowed = allowed_zap_recipients(event);
    prime_zap_recipient_pubkeys(&allowed).await;

    let mut filters = vec![Filter::new().kind(Kind::ZapReceipt).event(event.id).limit(500)];
    if let Some(ref c) = coord
        && let Ok(a_tag) = SingleLetterTag::from_char('a')
    {
        filters.push(
            Filter::new()
                .kind(Kind::ZapReceipt)
                .custom_tag(a_tag, c.clone())
                .limit(500),
        );
    }

    let Ok(receipts) = nostr_client::fetch(filters, nostr_client::FetchProfile::Ui).await else {
        return ArticleZapSummary::default();
    };

    let mut seen_ids: HashSet<EventId> = HashSet::new();
    let mut total_sats = 0u64;
    let mut zap_count = 0usize;
    let mut by_sender: HashMap<Option<String>, (u64, Option<String>)> = HashMap::new();

    for receipt in &receipts {
        if !seen_ids.insert(receipt.id) {
            continue;
        }
        let verified_opt = if let Some(ref c) = coord {
            verified_zap_with_comment_for_coordinate(receipt, Some(c), Some(&allowed))
                .map(|(z, _, cmt)| (z, cmt))
                .or_else(|| {
                    verified_zap_for_recipients(receipt, Some(&event.id), &allowed)
                        .map(|z| (z, None))
                })
        } else {
            verified_zap_for_recipients(receipt, Some(&event.id), &allowed).map(|z| (z, None))
        };

        if let Some((zap, comment)) = verified_opt {
            let sats = zap.amount_sats();
            if sats == 0 {
                continue;
            }
            zap_count += 1;
            total_sats = total_sats.saturating_add(sats);
            let sender_key = zap.sender.map(|pk| pk.to_hex());
            by_sender
                .entry(sender_key)
                .and_modify(|(acc, existing_cmt)| {
                    *acc = acc.saturating_add(sats);
                    if existing_cmt.is_none() && comment.is_some() {
                        *existing_cmt = comment.clone();
                    }
                })
                .or_insert((sats, comment));
        }
    }

    let mut top_zappers: Vec<VerifiedZapperEntry> = by_sender
        .into_iter()
        .map(|(sender_pubkey, (total_sats, comment))| VerifiedZapperEntry {
            sender_pubkey,
            total_sats,
            comment,
        })
        .collect();
    top_zappers.sort_compact_by_key(|z| std::cmp::Reverse(z.total_sats));
    top_zappers.truncate(8);

    ArticleZapSummary {
        total_sats,
        zap_count,
        top_zappers,
    }
}

#[component]
pub fn ArticleEngagementBar(
    event: NostrEvent,
    naddr: String,
    comment_count: usize,
    zap_summary: ArticleZapSummary,
    on_open_zap: EventHandler<()>,
    on_open_share: EventHandler<()>,
    on_open_comment: EventHandler<()>,
) -> Element {
    let nav = use_navigator();
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let event_id_hex = event.id.to_hex();
    let author_pubkey = event.pubkey.to_hex();
    let coord = get_coordinate(&event);
    let bookmark_ref = coord.clone().unwrap_or_else(|| event_id_hex.clone());

    let reaction = use_reaction(event_id_hex.clone(), author_pubkey.clone(), None);

    // Also count `#a` coordinate reactions so reactions targeting earlier edits carry forward.
    let mut extra_a_likes = use_signal(|| 0usize);
    let a_reaction_guard = use_stale_guard();
    let coord_for_reactions = coord.clone();
    use_effect(use_reactive(&coord_for_reactions, move |coord_opt| {
        let Some(c) = coord_opt else {
            extra_a_likes.set(0);
            return;
        };
        let stamp = a_reaction_guard.bump();
        spawn(async move {
            let Ok(a_tag) = SingleLetterTag::from_char('a') else {
                return;
            };
            let filter = Filter::new()
                .kind(Kind::Reaction)
                .custom_tag(a_tag, c)
                .limit(500);
            if let Ok(events) = nostr_client::fetch(filter, nostr_client::FetchProfile::Ui).await
                && !a_reaction_guard.is_stale(stamp)
            {
                let mut seen_authors = HashSet::new();
                for r in &events {
                    if r.content != "-" {
                        seen_authors.insert(r.pubkey);
                    }
                }
                extra_a_likes.set(seen_authors.len());
            }
        });
    }));

    // Keep reaction count at least as high as coordinate-level unique positive reactors.
    let coord_likes = *extra_a_likes.read();
    if coord_likes > *reaction.like_count.peek() {
        let mut sig = reaction.like_count;
        sig.set(coord_likes);
    }

    let is_bookmarked = coord
        .as_deref()
        .is_some_and(bookmarks::is_bookmarked)
        || bookmarks::is_bookmarked(&event_id_hex);
    let is_private_bookmark = coord
        .as_deref()
        .is_some_and(bookmarks::is_privately_bookmarked)
        || bookmarks::is_privately_bookmarked(&event_id_hex);
    let mut bookmark_busy = use_signal(|| false);

    let zapraiser_target =
        nostrblue_protocol::zap_splits::parse_zapraiser_sats(event.tags.as_slice());

    let toggle_public_bookmark = {
        let coord_c = coord.clone();
        let eid_c = event_id_hex.clone();
        let target = bookmark_ref.clone();
        move |_| {
            if !has_signer || *bookmark_busy.peek() {
                return;
            }
            let coord_inner = coord_c.clone();
            let eid_inner = eid_c.clone();
            let target_inner = target.clone();
            bookmark_busy.set(true);
            spawn(async move {
                let has_coord = coord_inner
                    .as_deref()
                    .is_some_and(bookmarks::is_bookmarked_peek);
                let has_eid = bookmarks::is_bookmarked_peek(&eid_inner);
                if has_coord || has_eid {
                    if let Some(c) = coord_inner
                        && has_coord
                    {
                        let _ = bookmarks::unbookmark_event(c).await;
                    }
                    if has_eid {
                        let _ = bookmarks::unbookmark_event(eid_inner).await;
                    }
                } else {
                    let _ = bookmarks::bookmark_event(target_inner).await;
                }
                bookmark_busy.set(false);
            });
        }
    };

    let toggle_private_bookmark = {
        let coord_c = coord.clone();
        let eid_c = event_id_hex.clone();
        let target = bookmark_ref.clone();
        move |_| {
            if !has_signer || *bookmark_busy.peek() {
                return;
            }
            let coord_inner = coord_c.clone();
            let eid_inner = eid_c.clone();
            let target_inner = target.clone();
            bookmark_busy.set(true);
            spawn(async move {
                let priv_coord = coord_inner
                    .as_deref()
                    .is_some_and(bookmarks::is_privately_bookmarked_peek);
                let priv_eid = bookmarks::is_privately_bookmarked_peek(&eid_inner);
                if priv_coord || priv_eid {
                    if let Some(c) = coord_inner
                        && priv_coord
                    {
                        let _ = bookmarks::unbookmark_event(c).await;
                    }
                    if priv_eid {
                        let _ = bookmarks::unbookmark_event(eid_inner).await;
                    }
                } else {
                    // Clean up any legacy public event-ID entry when moving a coordinate-addressed article to private.
                    if coord_inner.is_some() && bookmarks::is_bookmarked_peek(&eid_inner) {
                        let _ = bookmarks::unbookmark_event(eid_inner).await;
                    }
                    let _ = bookmarks::bookmark_event_private(target_inner).await;
                }
                bookmark_busy.set(false);
            });
        }
    };

    let quote_naddr = naddr.clone();

    rsx! {
        div { class: "space-y-5 pt-8 border-t border-border",
            // ZapRaiser goal bar (when tagged on the NIP-23 article)
            if let Some(target_sats) = zapraiser_target
                && target_sats > 0
            {
                {
                    let pct = ((zap_summary.total_sats as f64 / target_sats as f64) * 100.0)
                        .min(100.0)
                        .round() as u32;
                    rsx! {
                        div { class: "p-4 rounded-2xl bg-amber-500/8 border border-amber-500/25 space-y-2.5",
                            div { class: "flex items-center justify-between gap-2 text-xs",
                                div { class: "inline-flex items-center gap-1.5 font-semibold text-amber-600 dark:text-amber-400",
                                    ZapIcon { class: "w-4 h-4".to_string(), filled: true }
                                    span { "ZapRaiser Goal" }
                                }
                                span { class: "font-semibold tabular-nums text-foreground",
                                    "{format_sats_compact(zap_summary.total_sats)} / {format_sats_compact(target_sats)} sats ({pct}%)"
                                }
                            }
                            div { class: "h-2 w-full rounded-full bg-amber-500/15 overflow-hidden",
                                div {
                                    class: "h-full rounded-full bg-gradient-to-r from-amber-400 to-amber-500 transition-all duration-300",
                                    style: "width: {pct}%;",
                                }
                            }
                        }
                    }
                }
            }

            // Verified Top Zappers strip
            if !zap_summary.top_zappers.is_empty() {
                div { class: "flex items-center gap-2 flex-wrap",
                    span { class: "text-[11px] font-semibold uppercase tracking-[0.14em] text-muted-foreground mr-1",
                        "Top Zaps"
                    }
                    for (idx, zapper) in zap_summary.top_zappers.iter().enumerate() {
                        TopZapperChip {
                            key: "tz-{idx}-{zapper.total_sats}",
                            entry: zapper.clone(),
                        }
                    }
                }
            }

            // Primary action pill bar
            div { class: "flex items-center justify-between flex-wrap gap-2 py-2",
                div { class: "flex items-center flex-wrap gap-1.5",
                    ReactionButton {
                        reaction,
                        has_signer,
                        icon_class: "w-5 h-5".to_string(),
                        button_class: "px-3.5 py-2 rounded-full border border-border/80 hover:bg-red-500/10 gap-2 text-sm font-medium transition cursor-pointer".to_string(),
                        count_class: "text-sm tabular-nums".to_string(),
                    }

                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-2 px-3.5 py-2 rounded-full border border-border/80 hover:border-amber-500/50 hover:bg-amber-500/10 text-sm font-medium text-foreground hover:text-amber-600 dark:hover:text-amber-400 transition cursor-pointer",
                        onclick: move |_| on_open_zap.call(()),
                        ZapIcon {
                            class: if zap_summary.total_sats > 0 {
                                "w-4 h-4 text-amber-500".to_string()
                            } else {
                                "w-4 h-4".to_string()
                            },
                            filled: zap_summary.total_sats > 0,
                        }
                        span { class: "tabular-nums",
                            if zap_summary.total_sats > 0 {
                                "{format_sats_compact(zap_summary.total_sats)} sats"
                            } else {
                                "Zap"
                            }
                        }
                    }

                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-2 px-3.5 py-2 rounded-full border border-border/80 hover:bg-accent text-sm font-medium text-foreground transition cursor-pointer",
                        onclick: move |_| on_open_comment.call(()),
                        MessageCircleIcon { class: "w-4 h-4".to_string(), filled: false }
                        span { class: "tabular-nums",
                            if comment_count > 0 {
                                "{comment_count}"
                            } else {
                                "Comment"
                            }
                        }
                    }

                    if has_signer {
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1.5 px-3 py-2 rounded-full border border-border/80 hover:bg-accent text-sm font-medium text-foreground transition cursor-pointer",
                            title: "Quote article in a new note",
                            onclick: move |_| {
                                let _ = nav.push(Route::NoteNew {
                                    quote: Some(format!("nostr:{quote_naddr}")),
                                });
                            },
                            QuoteIcon { class: "w-4 h-4".to_string() }
                            span { class: "hidden sm:inline", "Quote" }
                        }
                    }
                }

                div { class: "flex items-center flex-wrap gap-1.5",
                    if has_signer {
                        button {
                            r#type: "button",
                            disabled: *bookmark_busy.read(),
                            class: if is_bookmarked {
                                "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-full bg-blue-500/12 text-blue-500 border border-blue-500/35 text-sm font-semibold transition cursor-pointer"
                            } else {
                                "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-full border border-border/80 hover:bg-accent text-sm font-medium text-foreground transition cursor-pointer"
                            },
                            onclick: toggle_public_bookmark,
                            BookmarkIcon { class: "w-4 h-4".to_string(), filled: is_bookmarked }
                            span {
                                if is_private_bookmark {
                                    "Saved Privately"
                                } else if is_bookmarked {
                                    "Saved"
                                } else {
                                    "Save"
                                }
                            }
                        }

                        button {
                            r#type: "button",
                            disabled: *bookmark_busy.read(),
                            title: if is_private_bookmark {
                                "Remove private NIP-51 bookmark"
                            } else {
                                "Save privately (NIP-44 encrypted NIP-51 bookmark)"
                            },
                            aria_label: "Private bookmark",
                            class: if is_private_bookmark {
                                "p-2 rounded-full bg-blue-500/12 text-blue-500 border border-blue-500/35 transition cursor-pointer"
                            } else {
                                "p-2 rounded-full border border-border/80 text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer"
                            },
                            onclick: toggle_private_bookmark,
                            LockIcon { class: "w-4 h-4".to_string() }
                        }

                        PinSaveButton {
                            content_type: crate::stores::pin_boards_store::PinContentType::Article,
                            reference: if let Some(ref c) = coord {
                                crate::stores::pin_boards_store::PinReference::Coordinate {
                                    address: c.clone(),
                                    relay_hint: None,
                                }
                            } else {
                                crate::stores::pin_boards_store::PinReference::Event {
                                    id: event_id_hex.clone(),
                                    relay_hint: None,
                                }
                            },
                            title: Some(get_title(&event)),
                            image: get_image(&event),
                            domain_preset: Some(crate::stores::pin_boards_store::BoardDomainId::Reading),
                            label: Some("Pin".to_string()),
                        }
                    }

                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-full border border-border/80 hover:bg-accent text-sm font-medium text-foreground transition cursor-pointer",
                        onclick: move |_| on_open_share.call(()),
                        ShareIcon { class: "w-4 h-4".to_string() }
                        span { class: "hidden sm:inline", "Share" }
                    }

                    crate::components::attestations::AttestationSummaryPill {
                        assertion_ref: nostrblue_protocol::attestations::assertion_ref_for_event(&event),
                        assertion_kind: event.kind.as_u16(),
                        fetch_on_mount: true,
                    }
                }
            }
        }
    }
}

#[component]
fn TopZapperChip(entry: VerifiedZapperEntry) -> Element {
    let pk = entry.sender_pubkey.clone().unwrap_or_default();
    let meta = use_author_metadata(pk.clone());
    let name = if entry.sender_pubkey.is_none() {
        "Anonymous".to_string()
    } else {
        meta.read()
            .as_ref()
            .and_then(crate::stores::profiles::display_name_or_name)
            .unwrap_or_else(|| truncate_pubkey(&pk))
    };
    let picture = if entry.sender_pubkey.is_some() {
        meta.read()
            .as_ref()
            .and_then(|m| m.picture.clone())
            .filter(|u| !u.trim().is_empty() && is_valid_http_url(u))
    } else {
        None
    };

    rsx! {
        div {
            class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full bg-amber-500/10 border border-amber-500/20 text-xs",
            title: entry.comment.clone().unwrap_or_else(|| format!("{name} zapped {} sats", entry.total_sats)),
            UserAvatar {
                picture,
                name: name.clone(),
                class: "w-4 h-4 rounded-full overflow-hidden shrink-0".to_string(),
                disc_class: "bg-amber-500/20 text-[9px] font-semibold text-amber-700 dark:text-amber-300".to_string(),
                alt: name.clone(),
            }
            span { class: "font-medium text-foreground max-w-[110px] truncate", "{name}" }
            span { class: "font-semibold text-amber-600 dark:text-amber-400 tabular-nums",
                "{format_sats_compact(entry.total_sats)}"
            }
        }
    }
}
