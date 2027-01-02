//! Wiki Detail Viewer — NIP-54 (`kind 30818`) full reader experience.
//!
//! Features:
//! - 52px frosted sticky header with `"N versions · Switch author"` WoT-ranked drawer,
//!   contextual `Edit` (author) vs `Fork` (non-author), `Aa` typography (`ArticleDisplayModal`),
//!   `Ask AI` (`QuickAiDrawer` with `AiContextKind::Wiki`), cross-platform `WikiDownloadMenu`,
//!   and `ShareModal`
//! - NKBIP/NIP cross-link banner when viewing `/wiki/nkbip-*` or `/wiki/nip-*`
//! - Shared Reader Kit (`ArticleDisplayModal`, `WikiOutline` + scroll-spy, NIP-84 highlights +
//!   `ArticleSelectionToolbar` + `ArticleHighlightModal`, `CommentThreadSection` +
//!   `use_comment_thread_for_coordinate`, `ZapModal`, `ProfileTrustBadge` + `ProfileTrustSheet`)
//! - NIP-25 `+`/`-` wiki voting, `Propose Merge` (kind `818`), `Defer` (NIP-54 `defer` tag),
//!   live `#w` backlinks across `30818` & `30041`, and NIP-25-backed Merge Requests panel.
use nostrblue_protocol::CompactSortExt;
use crate::components::content_menu::{ContentMenu, ContentMenuType};
use crate::components::icons::{
    AlertTriangleIcon, ArrowLeftIcon, BookOpenIcon, CheckIcon, ChevronDownIcon, ChevronUpIcon,
    GitMergeIcon, InfoIcon, Link2Icon, MessageCircleIcon, PenSquareIcon, Repeat2Icon, ShareIcon,
    UserIcon, UsersIcon, XIcon, ZapIcon,
};
#[cfg(feature = "ai_chat")]
use crate::components::icons::SparklesIcon;
use crate::components::modal::ModalSize;
use crate::components::viewers::article_viewer::display_modal::{
    article_measure_class, article_prose_classes, article_prose_style, article_surface_class,
    ArticleDisplayModal,
};
use crate::components::viewers::article_viewer::selection_toolbar::{
    clear_browser_selection, selection_listener_script, ArticleHighlightModal,
    ArticleSelectionToolbar, TextSelectionPayload,
};
use crate::components::viewers::article_viewer::toc_rail::{
    scroll_tracker_script, ArticleScrollTelemetry,
};
use crate::components::{
    CoordinateCommentsSection, Modal, Nip05Badge, NoteFollowReportBanner, PinSaveButton,
    ProfileTrustBadge, ProfileTrustSheet, ReadAloudButton, ReplyComposer, ShareModal, ShareTarget,
    Sheet, SheetContent, SheetHeader, SheetSide, SheetTitle, UserAvatar, WikiBacklinks,
    WikiDownloadMenu, WikiForwardLinks, WikiMetadataCard, WikiOutline, WikiPageContent,
    WikiPageNotFound, WikiPageSkeleton, WotAuthorCue, ZapModal,
};
use crate::hooks::{use_mute_block_cache, use_stale_guard};
use crate::stores::settings_store::{AppSettingsStoreExt, SETTINGS};
#[cfg(feature = "ai_chat")]
use nostrblue_core::lifecycle::{
    open_quick_ai_payload, AiContextKind, AiQuickPrompt, QuickAiPayload,
};
use crate::stores::wiki_store::{self, CachedWikiPage, RankedWikiVersion, WikiMetadata};
use crate::stores::{auth_store, nostr_client, profiles};
use crate::utils::format::format_npub_short;
use crate::utils::markdown::{ArticleHeading, ArticleHighlightSpan};
use crate::utils::nip54::WikiMergeRequest;
use crate::utils::nip84::{self, Highlight, HighlightColor};
use crate::utils::nips_registry::registry;
use crate::utils::parsing::asciidoc::detect_content_format_for_event;
use crate::utils::time::format_relative_time_ex;
use dioxus::prelude::*;
use nostrblue_core::stores::ui::i18n::tr;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostr::event::Event as NostrEvent;
use nostr::nips::nip19::ToBech32;
use nostr_sdk::prelude::{Coordinate, Filter, Kind, PublicKey};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

const WIKI_BODY_EL_ID: &str = "nb-wiki-article-body";

/// NIP-25 `+` / `-` voting strip for a wiki article (`kind 30818`).
#[component]
fn WikiVoteBar(
    event: NostrEvent,
    comment_count: usize,
    is_author: bool,
    fork_source_coord: Option<String>,
    on_reply: EventHandler<()>,
    on_zap: EventHandler<()>,
    on_propose_merge: EventHandler<()>,
    on_defer: EventHandler<()>,
    on_share: EventHandler<()>,
) -> Element {
    let mut upvotes = use_signal(|| 0usize);
    let mut downvotes = use_signal(|| 0usize);
    let mut my_vote = use_signal(|| None::<char>);
    let mut voting = use_signal(|| false);
    let mut last_ev_id = use_signal(|| None::<nostr::event::EventId>);
    let guard = use_stale_guard();
    let vote_guard = use_stale_guard();
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let my_pubkey = auth_store::AUTH_STATE.read().pubkey.clone();

    let ev_id = event.id;
    let ev_pubkey = event.pubkey.to_hex();
    let ev_id_hex = ev_id.to_hex();
    use_effect(use_reactive((&ev_id, &my_pubkey), move |(id, me)| {
        let token = guard.bump();
        vote_guard.bump();
        let session_gen = auth_store::session_generation();
        if *last_ev_id.peek() != Some(id) {
            last_ev_id.set(Some(id));
            upvotes.set(0);
            downvotes.set(0);
        }
        my_vote.set(None);
        voting.set(false);
        spawn(async move {
            let filter = Filter::new().kind(Kind::Reaction).event(id).limit(500);
            if let Ok(mut reactions) =
                nostr_client::fetch_events_db_merge(filter, Duration::from_secs(8)).await
            {
                if guard.is_stale(token) || !auth_store::session_current(session_gen) {
                    return;
                }
                reactions.sort_compact_by_key(|a| std::cmp::Reverse(a.created_at));
                let mut seen: HashSet<PublicKey> = HashSet::new();
                let mut pos = 0usize;
                let mut neg = 0usize;
                let mut mine = None;
                for r in reactions {
                    if !seen.insert(r.pubkey) {
                        continue;
                    }
                    let c = r.content.trim();
                    let vote = if c == "-" || c == "👎" {
                        neg += 1;
                        Some('-')
                    } else if c == "+" || c.is_empty() || c == "👍" || c == "❤️" || c == "🧡" {
                        pos += 1;
                        Some('+')
                    } else {
                        None
                    };
                    if let Some(ref m) = me
                        && r.pubkey.to_hex().eq_ignore_ascii_case(m)
                    {
                        mine = vote;
                    }
                }
                upvotes.set(pos);
                downvotes.set(neg);
                my_vote.set(mine);
            }
        });
    }));

    let make_vote = |mark: char| {
        let eid = ev_id_hex.clone();
        let author = ev_pubkey.clone();
        move |_| {
            if !*nostr_client::HAS_SIGNER.peek()
                || *voting.peek()
                || *my_vote.peek() == Some(mark)
            {
                return;
            }
            let prev = *my_vote.peek();
            let vote_token = vote_guard.bump();
            let session_gen = auth_store::session_generation();
            voting.set(true);
            let eid_c = eid.clone();
            let author_c = author.clone();
            spawn(async move {
                let res =
                    nostr_client::publish_reaction(eid_c, author_c, mark.to_string(), None).await;
                if vote_guard.is_stale(vote_token) || !auth_store::session_current(session_gen) {
                    return;
                }
                match res {
                    Ok(_) => {
                        if prev == Some('+') {
                            let cur = *upvotes.peek();
                            upvotes.set(cur.saturating_sub(1));
                        } else if prev == Some('-') {
                            let cur = *downvotes.peek();
                            downvotes.set(cur.saturating_sub(1));
                        }
                        if mark == '+' {
                            let cur = *upvotes.peek();
                            upvotes.set(cur + 1);
                        } else {
                            let cur = *downvotes.peek();
                            downvotes.set(cur + 1);
                        }
                        my_vote.set(Some(mark));
                    }
                    Err(e) => log::error!("Wiki vote failed: {e}"),
                }
                voting.set(false);
            });
        }
    };
    let on_upvote = make_vote('+');
    let on_downvote = make_vote('-');

    let current_vote = *my_vote.read();
    let is_busy = *voting.read();
    let can_propose_merge = is_author && fork_source_coord.is_some();

    rsx! {
        div { class: "flex items-center flex-wrap gap-2 py-3.5 border-y border-border/70 my-6",
            button {
                r#type: "button",
                disabled: !has_signer || is_busy,
                title: "Endorse this wiki version (+)",
                class: format!(
                    "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs sm:text-sm font-medium border transition cursor-pointer {}",
                    if current_vote == Some('+') {
                        "bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 border-emerald-500/30"
                    } else {
                        "bg-muted/50 text-foreground hover:bg-accent border-transparent"
                    },
                ),
                onclick: on_upvote,
                ChevronUpIcon { class: "w-4 h-4".to_string() }
                span { "{upvotes}" }
            }
            button {
                r#type: "button",
                disabled: !has_signer || is_busy,
                title: "Downvote this wiki version (-)",
                class: format!(
                    "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs sm:text-sm font-medium border transition cursor-pointer {}",
                    if current_vote == Some('-') {
                        "bg-rose-500/12 text-rose-700 dark:text-rose-300 border-rose-500/30"
                    } else {
                        "bg-muted/50 text-foreground hover:bg-accent border-transparent"
                    },
                ),
                onclick: on_downvote,
                ChevronDownIcon { class: "w-4 h-4".to_string() }
                span { "{downvotes}" }
            }
            button {
                r#type: "button",
                class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs sm:text-sm font-medium bg-muted/50 text-foreground hover:bg-accent transition cursor-pointer",
                onclick: move |_| on_reply.call(()),
                MessageCircleIcon { class: "w-4 h-4".to_string() }
                span { "{comment_count}" }
            }
            button {
                r#type: "button",
                class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs sm:text-sm font-medium bg-muted/50 text-foreground hover:bg-accent transition cursor-pointer",
                onclick: move |_| on_zap.call(()),
                ZapIcon { class: "w-4 h-4 text-amber-500".to_string() }
                span { "Zap" }
            }
            if can_propose_merge && has_signer {
                button {
                    r#type: "button",
                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs sm:text-sm font-medium bg-primary/12 text-primary hover:bg-primary/20 border border-primary/25 transition cursor-pointer",
                    onclick: move |_| on_propose_merge.call(()),
                    GitMergeIcon { class: "w-4 h-4".to_string() }
                    span { "Propose Merge" }
                }
            }
            if !is_author && has_signer {
                button {
                    r#type: "button",
                    title: "Defer your version of this topic to this author's article",
                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs sm:text-sm font-medium bg-muted/50 text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                    onclick: move |_| on_defer.call(()),
                    Repeat2Icon { class: "w-4 h-4".to_string() }
                    span { "Defer" }
                }
            }
            button {
                r#type: "button",
                class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs sm:text-sm font-medium bg-muted/50 text-foreground hover:bg-accent transition cursor-pointer ml-auto",
                onclick: move |_| on_share.call(()),
                ShareIcon { class: "w-4 h-4".to_string() }
                span { class: "hidden sm:inline", "Share" }
            }
        }
    }
}

/// Wiki page detail view (`/wiki/<npub>/<identifier>`, `/wiki/:slug`, or `/<naddr>`).
#[component]
pub fn WikiViewer(
    npub: String,
    identifier: String,
    #[props(default)] naddr: Option<String>,
    #[props(default)] prefetched: Option<CachedWikiPage>,
    #[props(default)] topic_versions: Option<Vec<RankedWikiVersion>>,
) -> Element {
    let nav = use_navigator();
    let toast = consume_toast();

    let mut loading = use_signal(|| prefetched.is_none());
    let mut page = use_signal(|| prefetched.clone());
    let mut error = use_signal(|| None::<String>);
    let mut versions = use_signal(|| topic_versions.clone().unwrap_or_default());

    // Reader Kit state (ToC, Display Modal, Highlights, Selection Toolbar).
    let mut headings = use_signal(Vec::<ArticleHeading>::new);
    let mut active_heading = use_signal(|| None::<String>);
    let mut highlights = use_signal(Vec::<Highlight>::new);
    let mut selection = use_signal(|| None::<TextSelectionPayload>);
    let mut quick_saving_hl = use_signal(|| false);
    let mut show_highlight_modal = use_signal(|| false);
    let mut show_display_modal = use_signal(|| false);

    // Modals & sheets.
    let mut show_versions_sheet = use_signal(|| false);
    let mut show_share_modal = use_signal(|| false);
    let mut show_zap_modal = use_signal(|| false);
    let mut show_trust_sheet = use_signal(|| false);
    let mut show_comment_composer = use_signal(|| false);
    let mut show_merge_modal = use_signal(|| false);
    let mut merge_reason = use_signal(String::new);
    let mut submitting_merge = use_signal(|| false);
    let mut show_defer_modal = use_signal(|| false);
    let mut defer_reason = use_signal(String::new);
    let mut submitting_defer = use_signal(|| false);
    let trust_ore_stats = use_signal(|| None);

    let load_guard = use_stale_guard();
    let versions_guard = use_stale_guard();
    let hl_guard = use_stale_guard();

    let (cached_muted_posts, cached_blocked_users, cached_muted_words) = use_mute_block_cache();
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let current_user_pk = auth_store::AUTH_STATE.read().pubkey.clone();
    let reader_prefs = SETTINGS.resolve().articles().cloned();

    // Load page (honoring prefetched instant paint + naddr hints + author-scoped redirect check).
    let naddr_for_load = naddr.clone();
    let prefetched_for_load = prefetched.clone();
    use_effect(use_reactive(
        (&npub, &identifier, &naddr_for_load, &prefetched_for_load),
        move |(n, id, naddr_opt, prefetched_opt)| {
            if !*nostr_client::CLIENT_INITIALIZED.read() {
                return;
            }
            let stamp = load_guard.bump();
            headings.set(Vec::new());
            active_heading.set(None);
            selection.set(None);
            error.set(None);

            // Instant 0ms paint when already cached or prefetched for this exact coordinate.
            if let Some(ref pre) = prefetched_opt
                && pre.article.identifier == id
                && pre
                    .event
                    .pubkey
                    .to_bech32()
                    .map(|b| b == n)
                    .unwrap_or(false)
            {
                page.set(Some(pre.clone()));
                loading.set(false);
            } else if let Some(cached) = wiki_store::get_cached_wiki_page_by_npub(&n, &id) {
                page.set(Some(cached));
                loading.set(false);
            } else {
                page.set(None);
                loading.set(true);
            }

            spawn(async move {
                // Only follow redirects authored by the requested page author, using a cycle-safe chain.
                if naddr_opt.is_none() {
                    let resolved = wiki_store::resolve_author_redirect_chain(&n, &id);
                    if !resolved.is_empty()
                        && nostrblue_protocol::nips::nip54::normalize_wiki_dtag(&resolved)
                            != nostrblue_protocol::nips::nip54::normalize_wiki_dtag(&id)
                    {
                        nav.replace(crate::route_paths::wiki_detail(&(n), &(resolved)));
                        return;
                    }
                }
                let res = if let Some(ref addr) = naddr_opt {
                    wiki_store::fetch_wiki_page_by_naddr(addr).await
                } else {
                    wiki_store::fetch_wiki_page(&n, &id).await
                };
                if load_guard.is_stale(stamp) {
                    return;
                }
                match res {
                    Ok(Some(p)) => {
                        let author_hex = p.event.pubkey.to_hex();
                        if profiles::get_cached_profile(&author_hex).is_none() {
                            profiles::queue_profile_request(author_hex);
                        }
                        page.set(Some(p));
                        loading.set(false);
                    }
                    Ok(None) => {
                        if page.peek().is_none() {
                            page.set(None);
                        }
                        loading.set(false);
                    }
                    Err(e) => {
                        if page.peek().is_none() {
                            error.set(Some(e));
                        }
                        loading.set(false);
                    }
                }
            });
        },
    ));

    // Fetch sibling author versions for the topic (powers `"N versions · Switch author"` drawer).
    let topic_versions_for_effect = topic_versions.clone();
    use_effect(use_reactive(
        (&identifier, &topic_versions_for_effect),
        move |(id, tv_opt)| {
            if let Some(tv) = tv_opt
                && !tv.is_empty()
            {
                versions.set(tv);
                return;
            }
            if !*nostr_client::CLIENT_INITIALIZED.read() {
                return;
            }
            let token = versions_guard.bump();
            spawn(async move {
                if let Ok(pages) = wiki_store::fetch_wiki_pages_by_topic(&id).await {
                    let ranked = wiki_store::rank_wiki_topic_versions(pages, None).await;
                    if !versions_guard.is_stale(token) {
                        versions.set(ranked);
                    }
                }
            });
        },
    ));

    // Fetch NIP-84 highlights for the active wiki coordinate.
    let active_a_tag_memo = use_memo(move || page.read().as_ref().map(|p| (p.a_tag.clone(), p.event.id.to_hex())));
    use_effect(move || {
        let Some((coord, eid)) = active_a_tag_memo() else {
            highlights.set(Vec::new());
            return;
        };
        let token = hl_guard.bump();
        spawn(async move {
            if let Ok(list) = nip84::fetch_highlights_for_article(&coord, Some(&eid), 100).await
                && !hl_guard.is_stale(token)
            {
                highlights.set(list);
            }
        });
    });

    // Scroll-spy telemetry for ToC (single active task; cancelled on update/unmount).
    let scroll_guard = use_stale_guard();
    let scroll_task = use_hook(|| std::rc::Rc::new(std::cell::RefCell::new(None::<dioxus::core::Task>)));
    let last_scroll_ids = use_hook(|| std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new())));
    let scroll_task_eff = scroll_task.clone();
    let last_scroll_ids_eff = last_scroll_ids.clone();
    use_effect(move || {
        let ids: Vec<String> = headings.read().iter().map(|h| h.id.clone()).collect();
        if *last_scroll_ids_eff.borrow() == ids
            && (ids.is_empty() || scroll_task_eff.borrow().is_some())
        {
            return;
        }
        if let Some(prev) = scroll_task_eff.borrow_mut().take() {
            prev.cancel();
        }
        let token = scroll_guard.bump();
        *last_scroll_ids_eff.borrow_mut() = ids.clone();
        if ids.is_empty() {
            let _ = document::eval(
                "if (window.__nbArticleScrollCleanup) { try { window.__nbArticleScrollCleanup(); } catch(_){} }",
            );
            return;
        }
        let script = scroll_tracker_script(WIKI_BODY_EL_ID, &ids);
        let mut eval = document::eval(&script);
        let task = spawn(async move {
            while let Ok(val) = eval.recv::<ArticleScrollTelemetry>().await {
                if scroll_guard.is_stale(token) {
                    break;
                }
                if *active_heading.peek() != val.active_heading {
                    active_heading.set(val.active_heading);
                }
            }
        });
        *scroll_task_eff.borrow_mut() = Some(task);
    });

    // Text selection listener for NIP-84 highlights (single active task; cancelled on update/unmount).
    let selection_guard = use_stale_guard();
    let selection_task =
        use_hook(|| std::rc::Rc::new(std::cell::RefCell::new(None::<dioxus::core::Task>)));
    let last_selection_ev =
        use_hook(|| std::rc::Rc::new(std::cell::RefCell::new(None::<String>)));
    let selection_task_eff = selection_task.clone();
    let last_selection_ev_eff = last_selection_ev.clone();
    use_effect(move || {
        let Some(ev_id_hex) = page.read().as_ref().map(|p| p.event.id.to_hex()) else {
            if let Some(prev) = selection_task_eff.borrow_mut().take() {
                prev.cancel();
            }
            let _ = selection_guard.bump();
            *last_selection_ev_eff.borrow_mut() = None;
            selection.set(None);
            let _ = document::eval(
                "if (window.__nbArticleSelectionCleanup) { try { window.__nbArticleSelectionCleanup(); } catch(_){} }",
            );
            return;
        };
        if *last_selection_ev_eff.borrow() == Some(ev_id_hex.clone())
            && selection_task_eff.borrow().is_some()
        {
            return;
        }
        if let Some(prev) = selection_task_eff.borrow_mut().take() {
            prev.cancel();
        }
        let token = selection_guard.bump();
        *last_selection_ev_eff.borrow_mut() = Some(ev_id_hex);
        let script = selection_listener_script(WIKI_BODY_EL_ID);
        let mut eval = document::eval(&script);
        let task = spawn(async move {
            while let Ok(payload) = eval.recv::<TextSelectionPayload>().await {
                if selection_guard.is_stale(token) {
                    break;
                }
                if payload.text.trim().is_empty() {
                    selection.set(None);
                } else {
                    selection.set(Some(payload));
                }
            }
        });
        *selection_task_eff.borrow_mut() = Some(task);
    });

    let scroll_task_drop = scroll_task.clone();
    let selection_task_drop = selection_task.clone();
    use_drop(move || {
        if let Some(prev) = scroll_task_drop.borrow_mut().take() {
            prev.cancel();
        }
        if let Some(prev) = selection_task_drop.borrow_mut().take() {
            prev.cancel();
        }
        let _ = document::eval(
            "if (window.__nbArticleScrollCleanup) { try { window.__nbArticleScrollCleanup(); } catch(_){} } if (window.__nbArticleSelectionCleanup) { try { window.__nbArticleSelectionCleanup(); } catch(_){} }",
        );
    });

    // NIP-22 comment thread state bridged through CoordinateCommentsSection.
    let mut comment_count_sig = use_signal(|| 0usize);
    let mut pending_comment_reply = use_signal(|| None::<NostrEvent>);

    let on_headings_ready = use_callback(move |list: Vec<ArticleHeading>| {
        if *headings.peek() != list {
            headings.set(list);
        }
    });

    let page_opt = page.read().clone();
    let versions_list = versions.read().clone();
    let version_count = versions_list.len();
    let spec_crosslink = registry::find(&identifier);

    let is_author = page_opt.as_ref().is_some_and(|p| {
        current_user_pk
            .as_deref()
            .is_some_and(|me| me.eq_ignore_ascii_case(&p.event.pubkey.to_hex()))
    });

    let surface_cls = article_surface_class(&reader_prefs);
    let measure_cls = article_measure_class(&reader_prefs);
    let prose_cls = article_prose_classes(&reader_prefs);
    let prose_style = article_prose_style(&reader_prefs);

    let inline_highlight_spans: Vec<ArticleHighlightSpan> = if reader_prefs.show_inline_highlights {
        highlights
            .read()
            .iter()
            .map(|h| ArticleHighlightSpan {
                id: h.event.id.to_hex(),
                quote: h.content.clone(),
                color_id: h.color.unwrap_or(HighlightColor::Gold).id().to_string(),
            })
            .collect()
    } else {
        Vec::new()
    };

    let header_title = page_opt
        .as_ref()
        .map(|p| p.article.title.clone())
        .unwrap_or_else(|| identifier.clone());

    let handle_create = move |id: String| {
        let topic = (!id.is_empty()).then_some(id.as_str());
        nav.push(crate::route_paths::wiki_new(None, None, topic));
    };

    let identifier_for_notfound = identifier.clone();

    rsx! {
        div { class: "min-h-dynamic-screen pb-mobile-shell sm:pb-safe-player {surface_cls}",
            // 52px frosted sticky header (Section 8A)
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
                div { class: "h-[52px] px-3 sm:px-4 flex items-center gap-2",
                    Link {
                        to: crate::route_paths::wiki_home(),
                        aria_label: "Back to Wiki",
                        class: "p-2 -ml-1 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition shrink-0",
                        ArrowLeftIcon { class: "w-5 h-5".to_string() }
                    }
                    h1 { class: "nb-font-editorial text-base sm:text-lg font-bold tracking-tight text-foreground truncate flex-1",
                        "{header_title}"
                    }

                    // "N versions · Switch author" pill
                    if version_count > 1 {
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-full text-xs font-medium bg-muted/70 text-foreground hover:bg-accent border border-border/60 transition shrink-0 cursor-pointer",
                            onclick: move |_| show_versions_sheet.set(true),
                            UsersIcon { class: "w-3.5 h-3.5 text-primary".to_string() }
                            span { "{version_count} versions" }
                            span { class: "hidden md:inline text-muted-foreground", "· Switch author" }
                        }
                    }

                    // Single contextual primary action: Edit (if author) or Fork (if non-author)
                    if let Some(ref p) = page_opt
                        && has_signer
                    {
                        if is_author {
                            Link {
                                to: crate::route_paths::wiki_new(Some(&(p.naddr.clone())), None, None),
                                class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium bg-primary text-primary-foreground hover:bg-primary/90 transition shrink-0",
                                PenSquareIcon { class: "w-3.5 h-3.5".to_string() }
                                span { class: "hidden sm:inline", "Edit" }
                            }
                        } else {
                            Link {
                                to: crate::route_paths::wiki_new(None, Some(&(p.naddr.clone())), None),
                                class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium bg-muted/70 text-foreground hover:bg-accent border border-border/60 transition shrink-0",
                                Repeat2Icon { class: "w-3.5 h-3.5".to_string() }
                                span { class: "hidden sm:inline", "Fork" }
                            }
                        }
                    }

                    // Save Wiki Page to Reading Board (NBIP-01)
                    if let Some(ref p) = page_opt {
                        PinSaveButton {
                            content_type: crate::stores::pin_boards_store::PinContentType::Wiki,
                            reference: crate::stores::pin_boards_store::PinReference::Coordinate {
                                address: format!("{}:{}:{}", p.event.kind.as_u16(), p.event.pubkey.to_hex(), p.article.identifier),
                                relay_hint: None,
                            },
                            title: Some(p.article.title.clone()),
                            domain_preset: Some(crate::stores::pin_boards_store::BoardDomainId::Reading),
                            label: Some("Save to Reading Board".to_string()),
                            icon_only: true,
                        }
                    }

                    // Reading typography settings (`Aa`) & Read-Aloud TTS
                    if let Some(ref p) = page_opt {
                        ReadAloudButton {
                            text: p.event.content.clone(),
                            title: Some(p.article.title.clone()),
                            compact: true,
                        }
                        button {
                            r#type: "button",
                            title: "Reading display settings",
                            class: "px-2.5 py-1.5 rounded-full text-xs font-serif font-bold hover:bg-accent text-muted-foreground hover:text-foreground transition shrink-0 cursor-pointer",
                            onclick: move |_| show_display_modal.set(true),
                            "Aa"
                        }
                    }

                    // Ask AI button (`#[cfg(feature = "ai_chat")]`)
                    {
                        #[cfg(feature = "ai_chat")]
                        if let Some(ref p) = page_opt {
                            let p_title = p.article.title.clone();
                            let p_slug = p.article.identifier.clone();
                            let p_npub = p.event.pubkey.to_bech32().unwrap_or_else(|_| p.event.pubkey.to_hex());
                            let p_content = p.event.content.clone();
                            rsx! {
                                button {
                                    r#type: "button",
                                    title: "Ask AI about this wiki article",
                                    class: "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-full text-xs font-medium bg-primary/10 text-primary hover:bg-primary/20 border border-primary/20 transition shrink-0 cursor-pointer",
                                    onclick: move |_| {
                                        let excerpt: String = p_content.chars().take(400).collect();
                                        let trimmed: String = p_content.chars().take(8000).collect();
                                        open_quick_ai_payload(QuickAiPayload {
                                            kind: AiContextKind::Wiki,
                                            title: p_title.clone(),
                                            subtitle: Some(format!("NIP-54 Wiki · /{p_slug}")),
                                            excerpt,
                                            system_context: format!("Wiki Article: {p_title} (slug: {p_slug})\n\n{trimmed}"),
                                            source_path: Some(crate::route_paths::wiki_detail(&p_npub, &p_slug)),
                                            suggested_prompts: vec![
                                                AiQuickPrompt::new("Explain simply", "Explain the core topic of this wiki article in plain, accessible terms."),
                                                AiQuickPrompt::new("Key concepts", "List and briefly explain the most important concepts and linked terms in this article."),
                                                AiQuickPrompt::new("Compare viewpoints", "Highlight any perspectives, assumptions, or areas where other wiki authors might frame this topic differently."),
                                                AiQuickPrompt::new("Claims to verify", "Identify the key factual or technical claims in this article that a reader should verify against primary sources."),
                                            ],
                                            auto_prompt: None,
                                        });
                                    },
                                    SparklesIcon { class: "w-3.5 h-3.5".to_string() }
                                    span { class: "hidden md:inline", "Ask AI" }
                                }
                            }
                        } else {
                            rsx! {}
                        }
                        #[cfg(not(feature = "ai_chat"))]
                        {
                            rsx! {}
                        }
                    }

                    if let Some(ref wiki_page) = page_opt {
                        WikiDownloadMenu { page: wiki_page.clone() }
                        button {
                            r#type: "button",
                            aria_label: "Share wiki article",
                            class: "p-2 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition shrink-0 cursor-pointer",
                            onclick: move |_| show_share_modal.set(true),
                            ShareIcon { class: "w-4.5 h-4.5".to_string() }
                        }
                    }
                }
            }

            div { class: "max-w-6xl mx-auto px-4 py-6",
                // NKBIP / NIP cross-link banner when viewing `/wiki/nkbip-*` or `/wiki/nip-*`
                if let Some(spec) = spec_crosslink {
                    div { class: "mb-5 rounded-2xl bg-primary/8 border border-primary/20 px-4 py-3 flex items-center justify-between gap-3 flex-wrap text-sm",
                        div { class: "flex items-center gap-2.5",
                            InfoIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                            span { class: "text-foreground",
                                "This topic is also documented in nostr.blue's Protocol Docs as "
                                strong { "{spec.badge()}: {spec.title}" }
                                "."
                            }
                        }
                        Link {
                            to: crate::route_paths::nip_detail(&(spec.route_id())),
                            class: "inline-flex items-center gap-1 px-3 py-1 rounded-full text-xs font-medium bg-primary text-primary-foreground hover:bg-primary/90 transition shrink-0",
                            "Open in Protocol Docs →"
                        }
                    }
                }

                if let Some(ref e) = *error.read() {
                    div { class: "rounded-2xl p-4 bg-destructive/10 border border-destructive/30 text-sm text-destructive mb-6",
                        "Error loading page: {e}"
                    }
                }

                if !*nostr_client::CLIENT_INITIALIZED.read()
                    || (*loading.read() && page_opt.is_none())
                {
                    WikiPageSkeleton {}
                } else if let Some(wiki_page) = page_opt.clone() {
                    {
                        let author_hex = wiki_page.event.pubkey.to_hex();
                        let author_profile = profiles::get_profile_tracked(&author_hex);
                        if author_profile.is_none() {
                            profiles::queue_profile_request(author_hex.clone());
                        }
                        let author_name = author_profile
                            .as_ref()
                            .and_then(profiles::display_name_or_name)
                            .unwrap_or_else(|| format_npub_short(&author_hex));
                        let author_picture = author_profile.as_ref().and_then(|p| p.picture.clone());
                        let author_nip05 = author_profile
                            .as_ref()
                            .and_then(|p| p.nip05.clone())
                            .filter(|s| !s.trim().is_empty());
                        let author_lud16 = author_profile.as_ref().and_then(|p| p.lud16.clone());
                        let author_lud06 = author_profile.as_ref().and_then(|p| p.lud06.clone());
                        let author_npub = wiki_page
                            .event
                            .pubkey
                            .to_bech32()
                            .unwrap_or_else(|_| author_hex.clone());
                        let time_ago = format_relative_time_ex(wiki_page.event.created_at, true, true);
                        let fmt = detect_content_format_for_event(
                            &wiki_page.event.content,
                            Some(30818),
                            wiki_page
                                .article
                                .mime_type
                                .as_ref()
                                .map(|m| m.standard.as_str()),
                            Some(wiki_page.event.created_at.as_secs()),
                        );

                        rsx! {
                            div { class: "flex flex-col lg:flex-row gap-8 items-start",
                                div { class: "flex-1 min-w-0 w-full {measure_cls}",
                                    NoteFollowReportBanner { event_id: wiki_page.event.id.to_hex() }

                                    div { id: "{WIKI_BODY_EL_ID}",
                                        WikiPageContent {
                                            page: wiki_page.clone(),
                                            show_header: true,
                                            container_id: Some(format!("{WIKI_BODY_EL_ID}-inner")),
                                            prose_class: Some(prose_cls.clone()),
                                            prose_style: Some(prose_style.clone()),
                                            highlights: inline_highlight_spans.clone(),
                                            on_headings_ready: Some(on_headings_ready),
                                        }
                                    }

                                    // Author trust card
                                    div { class: "mt-8 pt-6 border-t border-border/70",
                                        div { class: "rounded-2xl bg-card border border-border/60 p-4 flex items-center gap-3.5 flex-wrap",
                                            Link {
                                                to: crate::route_paths::profile(&(crate::utils::nips::nip19_urls::profile_route_id(&author_hex))),
                                                class: "shrink-0",
                                                UserAvatar {
                                                    picture: author_picture.clone(),
                                                    name: author_name.clone(),
                                                    class: "w-11 h-11 rounded-full".to_string(),
                                                    author_pubkey: Some(author_hex.clone()),
                                                }
                                            }
                                            div { class: "flex-1 min-w-0",
                                                div { class: "flex items-center gap-2 flex-wrap",
                                                    Link {
                                                        to: crate::route_paths::profile(&(crate::utils::nips::nip19_urls::profile_route_id(&author_hex))),
                                                        class: "font-semibold text-foreground hover:text-primary transition truncate",
                                                        "{author_name}"
                                                    }
                                                    if let Some(ref nip05) = author_nip05 {
                                                        Nip05Badge {
                                                            pubkey: author_hex.clone(),
                                                            nip05: nip05.clone(),
                                                            show_address: false,
                                                        }
                                                    }
                                                    ProfileTrustBadge {
                                                        pubkey_hex: author_hex.clone(),
                                                        is_own_profile: is_author,
                                                        on_open_sheet: move |_| show_trust_sheet.set(true),
                                                    }
                                                }
                                                div { class: "flex items-center gap-3 mt-1 text-xs text-muted-foreground flex-wrap",
                                                    span { "Updated {time_ago}" }
                                                    Link {
                                                        to: crate::route_paths::profile(&(crate::utils::nips::nip19_urls::profile_route_id(&author_hex))),
                                                        class: "inline-flex items-center gap-1 hover:text-foreground transition",
                                                        UserIcon { class: "w-3.5 h-3.5".to_string() }
                                                        "Profile"
                                                    }
                                                    Link {
                                                        to: crate::route_paths::wiki_slug(&(author_npub.clone()), None),
                                                        class: "inline-flex items-center gap-1 hover:text-foreground transition",
                                                        BookOpenIcon { class: "w-3.5 h-3.5".to_string() }
                                                        "More articles"
                                                    }
                                                }
                                            }
                                            ContentMenu {
                                                content_type: ContentMenuType::Wiki,
                                                author_pubkey: author_hex.clone(),
                                                naddr: wiki_page.naddr.clone(),
                                                event_id: Some(wiki_page.event.id.to_hex()),
                                                title: Some(wiki_page.article.title.clone()),
                                            }
                                        }
                                    }

                                    // NIP-25 `+`/`-` votes, Zap, Propose Merge, Defer, Share
                                    WikiVoteBar {
                                        event: wiki_page.event.clone(),
                                        comment_count: *comment_count_sig.read(),
                                        is_author,
                                        fork_source_coord: wiki_page.article.fork_source.clone(),
                                        on_reply: move |_| {
                                            let cur = *show_comment_composer.peek();
                                            show_comment_composer.set(!cur);
                                        },
                                        on_zap: move |_| show_zap_modal.set(true),
                                        on_propose_merge: move |_| show_merge_modal.set(true),
                                        on_defer: move |_| show_defer_modal.set(true),
                                        on_share: move |_| show_share_modal.set(true),
                                    }

                                    if !wiki_page.forward_links.is_empty() {
                                        div { class: "mt-6",
                                            WikiForwardLinks {
                                                links: wiki_page.forward_links.clone(),
                                                author_npub: Some(author_npub.clone()),
                                            }
                                        }
                                    }

                                    // Live `#w` Backlinks across `30818` & `30041`
                                    BacklinksCollapsiblePanel {
                                        identifier: wiki_page.article.identifier.clone(),
                                    }

                                    // NIP-54 Merge Requests panel (for page author)
                                    if is_author {
                                        MergeRequestsPanel {
                                            a_tag: wiki_page.a_tag.clone(),
                                            current_page: wiki_page.clone(),
                                            on_merged: move |updated: CachedWikiPage| {
                                                page.set(Some(updated));
                                            },
                                        }
                                    }

                                    // NIP-22 Threaded Comments
                                    div { class: "mt-8 pt-6 border-t border-border/70",
                                        if *show_comment_composer.read() && has_signer {
                                            div { class: "mb-6",
                                                ReplyComposer {
                                                    target: wiki_page.event.clone(),
                                                    root_event: None,
                                                    on_close: move |_| show_comment_composer.set(false),
                                                    on_success: move |new_ev: NostrEvent| {
                                                        pending_comment_reply.set(Some(new_ev));
                                                        show_comment_composer.set(false);
                                                    },
                                                }
                                            }
                                        }
                                        CoordinateCommentsSection {
                                            root: wiki_page.event.clone(),
                                            coordinate: Some(
                                                Coordinate::new(
                                                    wiki_page.event.kind,
                                                    wiki_page.event.pubkey,
                                                )
                                                .identifier(&wiki_page.article.identifier),
                                            ),
                                            pending_reply: Some(pending_comment_reply),
                                            on_count_change: move |c: usize| {
                                                comment_count_sig.set(c);
                                            },
                                            cached_muted_posts: cached_muted_posts.read().clone(),
                                            cached_blocked_users: cached_blocked_users.read().clone(),
                                            cached_muted_words: cached_muted_words.read().clone(),
                                            trailing: if has_signer {
                                                Some(rsx! {
                                                    button {
                                                        r#type: "button",
                                                        class: "px-3 py-1.5 rounded-full text-xs font-medium bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                                                        onclick: move |_| show_comment_composer.set(true),
                                                        "Add Comment"
                                                    }
                                                })
                                            } else {
                                                None
                                            },
                                        }
                                    }
                                }

                                // Sticky sidebar (`WikiMetadataCard` + `WikiOutline` with scroll-spy)
                                aside { class: "hidden lg:block w-60 shrink-0",
                                    div { class: "sticky top-[72px] max-h-[calc(100dvh-96px)] overflow-y-auto scrollbar-minimal space-y-4",
                                        WikiMetadataCard {
                                            metadata: WikiMetadata {
                                                identifier: wiki_page.article.identifier.clone(),
                                                title: wiki_page.article.title.clone(),
                                                summary: wiki_page.article.summary.clone(),
                                                author_pubkey: author_hex.clone(),
                                                created_at: wiki_page.event.created_at.as_secs(),
                                                naddr: wiki_page.article.naddr.clone(),
                                            },
                                            format_label: Some(fmt.label().to_string()),
                                            seen_on: wiki_page.seen_on.clone(),
                                        }
                                        WikiOutline {
                                            headings: headings.read().clone(),
                                            active_heading: active_heading.read().clone(),
                                            class: "rounded-2xl bg-card border border-border/60 shadow-xs p-4".to_string(),
                                        }
                                    }
                                }
                            }

                            // Selection-to-highlight floating toolbar
                            if let Some(sel) = selection.read().clone() {
                                {
                                    let sel_quick = sel.clone();
                                    let sel_copy = sel.clone();
                                    let sel_quote = sel.clone();
                                    let coord_hl = wiki_page.a_tag.clone();
                                    let auth_hl = author_hex.clone();
                                    let tags_hl = wiki_page.article.topics.clone();
                                    let coord_quote = wiki_page.a_tag.clone();
                                    let auth_quote = author_hex.clone();
                                    let tags_quote = wiki_page.article.topics.clone();
                                    rsx! {
                                        ArticleSelectionToolbar {
                                            selection: sel,
                                            quick_saving: *quick_saving_hl.read(),
                                            on_quick_highlight: move |_| {
                                                if *quick_saving_hl.peek() {
                                                    return;
                                                }
                                                let s = sel_quick.clone();
                                                let c = coord_hl.clone();
                                                let a = auth_hl.clone();
                                                let t = tags_hl.clone();
                                                quick_saving_hl.set(true);
                                                spawn(async move {
                                                    match nip84::create_article_highlight(
                                                        &s.text,
                                                        &c,
                                                        &a,
                                                        s.context.as_deref(),
                                                        None,
                                                        Some(HighlightColor::Gold),
                                                        t,
                                                        None,
                                                    ).await {
                                                        Ok(ev) => {
                                                            if let Some(hl) = nip84::parse_highlight(&ev) {
                                                                highlights.write().push(hl);
                                                            }
                                                            selection.set(None);
                                                            clear_browser_selection();
                                                            toast.success(
                                                                "Highlight published".to_string(),
                                                                ToastOptions::new().duration(Duration::from_secs(2)),
                                                            );
                                                        }
                                                        Err(e) => toast.error(
                                                            format!("Highlight failed: {e}"),
                                                            ToastOptions::new().duration(Duration::from_secs(4)),
                                                        ),
                                                    }
                                                    quick_saving_hl.set(false);
                                                });
                                            },
                                            on_annotate: move |_| show_highlight_modal.set(true),
                                            on_quote: move |_| {
                                                let s = sel_quote.clone();
                                                let c = coord_quote.clone();
                                                let a = auth_quote.clone();
                                                let t = tags_quote.clone();
                                                spawn(async move {
                                                    match nip84::create_article_highlight(
                                                        &s.text,
                                                        &c,
                                                        &a,
                                                        s.context.as_deref(),
                                                        None,
                                                        Some(HighlightColor::Gold),
                                                        t.clone(),
                                                        None,
                                                    )
                                                    .await
                                                    {
                                                        Ok(ev) => {
                                                            if let Some(hl) = nip84::parse_highlight(&ev) {
                                                                highlights.write().push(hl);
                                                            }
                                                            match nip84::publish_highlight_quote_note(
                                                                &ev, None, &t,
                                                            )
                                                            .await
                                                            {
                                                                Ok(_) => {
                                                                    selection.set(None);
                                                                    clear_browser_selection();
                                                                    toast.success(
                                                                        "Highlight quote published".to_string(),
                                                                        ToastOptions::new()
                                                                            .duration(Duration::from_secs(3)),
                                                                    );
                                                                }
                                                                Err(e) => toast.error(
                                                                    format!("Quote note failed: {e}"),
                                                                    ToastOptions::new()
                                                                        .duration(Duration::from_secs(4)),
                                                                ),
                                                            }
                                                        }
                                                        Err(e) => toast.error(
                                                            format!("Highlight failed: {e}"),
                                                            ToastOptions::new()
                                                                .duration(Duration::from_secs(4)),
                                                        ),
                                                    }
                                                });
                                            },
                                            on_copy: move |_| {
                                                let text = sel_copy.text.clone();
                                                spawn(async move {
                                                    let _ = crate::platform::clipboard::copy_to_clipboard(&text).await;
                                                });
                                                selection.set(None);
                                                clear_browser_selection();
                                            },
                                            on_clear: move |_| {
                                                selection.set(None);
                                                clear_browser_selection();
                                            },
                                        }
                                    }
                                }
                            }

                            // Highlight annotation modal
                            if *show_highlight_modal.read()
                                && let Some(sel) = selection.read().clone()
                            {
                                ArticleHighlightModal {
                                    selection: sel,
                                    article_title: wiki_page.article.title.clone(),
                                    coordinate: wiki_page.a_tag.clone(),
                                    author_pubkey: author_hex.clone(),
                                    hashtags: wiki_page.article.topics.clone(),
                                    on_created: move |hl: Highlight| {
                                        highlights.write().push(hl);
                                        show_highlight_modal.set(false);
                                        selection.set(None);
                                        clear_browser_selection();
                                    },
                                    on_close: move |_| show_highlight_modal.set(false),
                                }
                            }

                            // Confirm Defer modal (destructive: replaces user's own page at d = <slug>)
                            if *show_defer_modal.read() {
                                {
                                    let target_p = wiki_page.clone();
                                    let slug = wiki_page.article.identifier.clone();
                                    let target_author = author_name.clone();
                                    rsx! {
                                        Modal {
                                            open: show_defer_modal,
                                            on_close: move |_| {
                                                if !*submitting_defer.peek() {
                                                    show_defer_modal.set(false);
                                                }
                                            },
                                            title: Some("Defer Wiki Topic (NIP-54)".to_string()),
                                            size: Some(ModalSize::Md),
                                            div { class: "p-4 space-y-4",
                                                div { class: "rounded-xl bg-amber-500/10 border border-amber-500/30 p-3 text-sm text-foreground space-y-1",
                                                    p { class: "font-semibold", "This replaces your own article at this topic" }
                                                    p { class: "text-xs text-muted-foreground",
                                                        "Deferring publishes a new kind 30818 event under your account at "
                                                        code { class: "font-mono text-foreground", "d = {slug}" }
                                                        " pointing to {target_author}'s version. Any existing wiki page you authored at this slug will be overwritten."
                                                    }
                                                }
                                                textarea {
                                                    class: "w-full min-h-[84px] px-3 py-2 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                                                    placeholder: "Optional note explaining why you defer to this version…",
                                                    value: "{defer_reason}",
                                                    oninput: move |e| defer_reason.set(e.value()),
                                                }
                                                div { class: "flex justify-end gap-2",
                                                    button {
                                                        r#type: "button",
                                                        disabled: *submitting_defer.read(),
                                                        class: "px-3.5 py-1.5 rounded-full text-sm hover:bg-accent disabled:opacity-50 transition cursor-pointer",
                                                        onclick: move |_| show_defer_modal.set(false),
                                                        {tr("common.cancel")}
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        disabled: *submitting_defer.read(),
                                                        class: "inline-flex items-center gap-1.5 px-4 py-1.5 rounded-full text-sm font-medium bg-destructive text-destructive-foreground hover:bg-destructive/90 disabled:opacity-50 transition cursor-pointer",
                                                        onclick: move |_| {
                                                            if *submitting_defer.peek() {
                                                                return;
                                                            }
                                                            let p = target_p.clone();
                                                            let reason = defer_reason.peek().trim().to_string();
                                                            let session_gen = auth_store::session_generation();
                                                            submitting_defer.set(true);
                                                            spawn(async move {
                                                                let res = wiki_store::publish_wiki_deferral(
                                                                    &p,
                                                                    if reason.is_empty() { None } else { Some(reason.as_str()) },
                                                                )
                                                                .await;
                                                                if !auth_store::session_current(session_gen) {
                                                                    submitting_defer.set(false);
                                                                    return;
                                                                }
                                                                match res {
                                                                    Ok(_) => {
                                                                        show_defer_modal.set(false);
                                                                        defer_reason.set(String::new());
                                                                        toast.success(
                                                                            "Deferred to this version".to_string(),
                                                                            ToastOptions::new()
                                                                                .description("Published NIP-54 defer tag endorsing this author's article.")
                                                                                .duration(Duration::from_secs(4)),
                                                                        );
                                                                    }
                                                                    Err(e) => toast.error(
                                                                        "Defer failed".to_string(),
                                                                        ToastOptions::new()
                                                                            .description(e)
                                                                            .duration(Duration::from_secs(5)),
                                                                    ),
                                                                }
                                                                submitting_defer.set(false);
                                                            });
                                                        },
                                                        Repeat2Icon { class: "w-4 h-4".to_string() }
                                                        if *submitting_defer.read() { "Deferring…" } else { "Confirm Defer" }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            // Propose Merge modal (for own forks)
                            if *show_merge_modal.read()
                                && let Some(ref target_coord) = wiki_page.article.fork_source
                            {
                                {
                                    let target_a = target_coord.clone();
                                    let target_pk = target_coord.split(':').nth(1).unwrap_or("").to_string();
                                    let source_eid = wiki_page.event.id.to_hex();
                                    let base_eid = wiki_page
                                        .article
                                        .fork_ref
                                        .as_ref()
                                        .and_then(|f| f.event_id.clone())
                                        .filter(|s| !s.trim().is_empty());
                                    let base_hint = wiki_page
                                        .article
                                        .fork_ref
                                        .as_ref()
                                        .and_then(|f| f.relay_hint.clone())
                                        .filter(|s| !s.trim().is_empty());
                                    rsx! {
                                        Modal {
                                            open: show_merge_modal,
                                            on_close: move |_| show_merge_modal.set(false),
                                            title: Some("Propose Merge Request (NIP-54)".to_string()),
                                            size: Some(ModalSize::Md),
                                            div { class: "p-4 space-y-4",
                                                p { class: "text-sm text-muted-foreground",
                                                    "Send a kind 818 merge request inviting the original author to merge your updated fork."
                                                }
                                                textarea {
                                                    class: "w-full min-h-[100px] px-3 py-2 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                                                    placeholder: "Describe what you improved or fixed (optional)...",
                                                    value: "{merge_reason}",
                                                    oninput: move |e| merge_reason.set(e.value()),
                                                }
                                                div { class: "flex justify-end gap-2",
                                                    button {
                                                        r#type: "button",
                                                        class: "px-3.5 py-1.5 rounded-full text-sm hover:bg-accent transition cursor-pointer",
                                                        onclick: move |_| show_merge_modal.set(false),
                                                        {tr("common.cancel")}
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        disabled: *submitting_merge.read() || target_pk.is_empty(),
                                                        class: "inline-flex items-center gap-1.5 px-4 py-1.5 rounded-full text-sm font-medium bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 transition cursor-pointer",
                                                        onclick: move |_| {
                                                            let ta = target_a.clone();
                                                            let tpk = target_pk.clone();
                                                            let sid = source_eid.clone();
                                                            let beid = base_eid.clone();
                                                            let bhint = base_hint.clone();
                                                            let reason = merge_reason.peek().trim().to_string();
                                                            submitting_merge.set(true);
                                                            spawn(async move {
                                                                match wiki_store::publish_merge_request(
                                                                    &ta,
                                                                    &tpk,
                                                                    &sid,
                                                                    beid.as_deref(),
                                                                    bhint.as_deref(),
                                                                    if reason.is_empty() { None } else { Some(reason.as_str()) },
                                                                ).await {
                                                                    Ok(_) => {
                                                                        show_merge_modal.set(false);
                                                                        merge_reason.set(String::new());
                                                                        toast.success(
                                                                            "Merge request sent".to_string(),
                                                                            ToastOptions::new().duration(Duration::from_secs(3)),
                                                                        );
                                                                    }
                                                                    Err(e) => toast.error(
                                                                        format!("Merge request failed: {e}"),
                                                                        ToastOptions::new().duration(Duration::from_secs(5)),
                                                                    ),
                                                                }
                                                                submitting_merge.set(false);
                                                            });
                                                        },
                                                        GitMergeIcon { class: "w-4 h-4".to_string() }
                                                        if *submitting_merge.read() { "Sending…" } else { "Send Merge Request" }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            // Share modal
                            if *show_share_modal.read() {
                                ShareModal {
                                    target: ShareTarget::event(&wiki_page.event, None),
                                    on_close: move |_| show_share_modal.set(false),
                                }
                            }

                            // Zap modal
                            if *show_zap_modal.read() {
                                ZapModal {
                                    recipient_pubkey: author_hex.clone(),
                                    recipient_name: author_name.clone(),
                                    lud16: author_lud16,
                                    lud06: author_lud06,
                                    event_id: Some(wiki_page.event.id.to_hex()),
                                    on_close: move |_| show_zap_modal.set(false),
                                }
                            }

                            // Profile Trust Sheet
                            if *show_trust_sheet.read() {
                                ProfileTrustSheet {
                                    open: show_trust_sheet,
                                    pubkey_hex: author_hex,
                                    display_name: author_name,
                                    ore_stats: trust_ore_stats,
                                }
                            }
                        }
                    }
                } else {
                    WikiPageNotFound {
                        identifier: identifier_for_notfound.clone(),
                        can_create: has_signer,
                        on_create: handle_create,
                    }
                }
            }

            // Reading Display Settings Modal (`Aa`)
            if *show_display_modal.read() {
                ArticleDisplayModal {
                    on_close: move |_| show_display_modal.set(false),
                }
            }

            // WoT-Ranked Version Switcher Sheet ("N versions · Switch author")
            if *show_versions_sheet.read() {
                Sheet {
                    open: true,
                    on_open_change: move |open: bool| show_versions_sheet.set(open),
                SheetContent {
                    side: SheetSide::Right,
                    class: Some("w-full max-w-md bg-background border-l border-border p-0 flex flex-col".to_string()),
                    SheetHeader {
                        class: Some("px-5 py-4 border-b border-border/70".to_string()),
                        SheetTitle {
                            "Versions of \"{identifier}\" ({version_count})"
                        }
                    }
                    div { class: "flex-1 overflow-y-auto scrollbar-styled p-4 space-y-2.5",
                        for rv in versions_list.iter() {
                            {
                                let v_pk = rv.page.event.pubkey.to_hex();
                                let v_npub = rv.page.event.pubkey.to_bech32().unwrap_or_else(|_| v_pk.clone());
                                let v_profile = profiles::get_profile_tracked(&v_pk);
                                if v_profile.is_none() {
                                    profiles::queue_profile_request(v_pk.clone());
                                }
                                let v_name = v_profile
                                    .as_ref()
                                    .and_then(profiles::display_name_or_name)
                                    .unwrap_or_else(|| format_npub_short(&v_pk));
                                let v_pic = v_profile.as_ref().and_then(|p| p.picture.clone());
                                let v_time = format_relative_time_ex(rv.page.event.created_at, true, true);
                                let is_active = page_opt
                                    .as_ref()
                                    .is_some_and(|cur| cur.a_tag == rv.page.a_tag);
                                let v_id = rv.page.article.identifier.clone();
                                let pos = rv.positive_votes;
                                let neg = rv.negative_votes;
                                let deferred_out = rv.rank.has_deferred_out;
                                let defer_in = rv.rank.deferrals_in;
                                rsx! {
                                    button {
                                        key: "{rv.page.a_tag}",
                                        r#type: "button",
                                        class: format!(
                                            "w-full text-left rounded-2xl p-3.5 border transition cursor-pointer flex items-start gap-3 {}",
                                            if is_active {
                                                "bg-primary/8 border-primary/40"
                                            } else {
                                                "bg-card border-border/60 hover:border-primary/30"
                                            },
                                        ),
                                        onclick: move |_| {
                                            show_versions_sheet.set(false);
                                            nav.push(crate::route_paths::wiki_detail(&(v_npub.clone()), &(v_id.clone())));
                                        },
                                        UserAvatar {
                                            picture: v_pic,
                                            name: v_name.clone(),
                                            class: "w-9 h-9 rounded-full shrink-0".to_string(),
                                            author_pubkey: Some(v_pk.clone()),
                                        }
                                        div { class: "flex-1 min-w-0 space-y-1",
                                            div { class: "flex items-center gap-1.5 flex-wrap",
                                                span { class: "text-sm font-semibold text-foreground truncate", "{v_name}" }
                                                WotAuthorCue { author_pubkey: v_pk.clone() }
                                                if is_active {
                                                    span { class: "px-1.5 py-0.5 rounded-full text-[10px] font-semibold bg-primary/15 text-primary",
                                                        "Viewing"
                                                    }
                                                }
                                                if deferred_out {
                                                    span { class: "px-1.5 py-0.5 rounded-full text-[10px] font-medium bg-amber-500/12 text-amber-700 dark:text-amber-300",
                                                        "Deferred"
                                                    }
                                                }
                                                if defer_in > 0 {
                                                    span { class: "px-1.5 py-0.5 rounded-full text-[10px] font-medium bg-emerald-500/12 text-emerald-700 dark:text-emerald-300",
                                                        "{defer_in} deferred here"
                                                    }
                                                }
                                            }
                                            if let Some(ref sum) = rv.page.article.summary {
                                                p { class: "text-xs text-muted-foreground line-clamp-2", "{sum}" }
                                            }
                                            div { class: "flex items-center gap-3 text-[11px] text-muted-foreground",
                                                span { "{v_time}" }
                                                if pos > 0 || neg > 0 {
                                                    span { class: "font-mono", "+{pos} / -{neg}" }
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
            }
        }
    }
}

/// Live collapsible backlinks panel (always rendered; loads live `#w` refs across `30818` & `30041`).
#[component]
fn BacklinksCollapsiblePanel(identifier: String) -> Element {
    let mut is_expanded = use_signal(|| false);
    let mut count = use_signal(|| None::<usize>);
    let expanded = *is_expanded.read();

    rsx! {
        div { class: "mt-8 pt-6 border-t border-border/70",
            button {
                r#type: "button",
                class: "w-full flex items-center justify-between text-left group cursor-pointer",
                onclick: move |_| is_expanded.set(!expanded),
                div { class: "flex items-center gap-2",
                    Link2Icon { class: "w-4.5 h-4.5 text-muted-foreground".to_string() }
                    h4 { class: "text-sm font-semibold text-foreground", "Pages linking here" }
                    if let Some(n) = *count.read() {
                        span { class: "px-2 py-0.5 text-xs font-medium rounded-full bg-primary/10 text-primary",
                            "{n}"
                        }
                    }
                }
                ChevronDownIcon {
                    class: if expanded {
                        "w-4.5 h-4.5 text-muted-foreground transition-transform".to_string()
                    } else {
                        "w-4.5 h-4.5 text-muted-foreground transition-transform -rotate-90".to_string()
                    },
                }
            }
            if expanded {
                div { class: "mt-4",
                    WikiBacklinks {
                        identifier,
                        class: "rounded-2xl bg-muted/30 border border-border/60 p-4".to_string(),
                        on_count: move |n: usize| count.set(Some(n)),
                    }
                }
            }
        }
    }
}

/// Collapsible merge requests panel backed by NIP-25 `+`/`-` reactions on `kind 818`.
#[component]
fn MergeRequestsPanel(
    a_tag: String,
    current_page: CachedWikiPage,
    on_merged: Callback<CachedWikiPage>,
) -> Element {
    let mut is_expanded = use_signal(|| false);
    let mut is_loading = use_signal(|| false);
    let mut merge_requests = use_signal(Vec::<WikiMergeRequest>::new);
    let mut decisions = use_signal(HashMap::<String, char>::new);
    let mut has_fetched = use_signal(|| false);
    let mut fetched_for = use_signal(|| None::<String>);
    let fetch_guard = use_stale_guard();

    let author_pk = current_page.event.pubkey.to_hex();
    use_effect(use_reactive(&a_tag, move |tag| {
        if fetched_for.peek().as_deref() != Some(tag.as_str()) {
            fetch_guard.bump();
            merge_requests.set(Vec::new());
            decisions.set(HashMap::new());
            has_fetched.set(false);
            is_loading.set(false);
            fetched_for.set(Some(tag.clone()));
        }
        let expanded = *is_expanded.read();
        let fetched = *has_fetched.read();
        if expanded && !fetched {
            let stamp = fetch_guard.bump();
            let apk = author_pk.clone();
            spawn(async move {
                is_loading.set(true);
                match wiki_store::fetch_wiki_merge_requests(&tag, 30).await {
                    Ok(requests) => {
                        if fetch_guard.is_stale(stamp) {
                            return;
                        }
                        let ids: Vec<String> = requests.iter().map(|r| r.event_id.clone()).collect();
                        let dec_map = wiki_store::fetch_mr_decisions_by_author(&apk, &ids).await;
                        if fetch_guard.is_stale(stamp) {
                            return;
                        }
                        for req in &requests {
                            if profiles::get_cached_profile(&req.pubkey).is_none() {
                                profiles::queue_profile_request(req.pubkey.clone());
                            }
                        }
                        decisions.set(dec_map);
                        merge_requests.set(requests);
                    }
                    Err(e) => {
                        if !fetch_guard.is_stale(stamp) {
                            log::error!("Failed to fetch merge requests: {e}");
                        }
                    }
                }
                if !fetch_guard.is_stale(stamp) {
                    is_loading.set(false);
                    has_fetched.set(true);
                }
            });
        }
    }));

    let expanded = *is_expanded.read();
    let requests = merge_requests.read();
    let decs = decisions.read();
    let pending_count = requests
        .iter()
        .filter(|r| !decs.contains_key(&r.event_id))
        .count();

    rsx! {
        div { class: "mt-8 pt-6 border-t border-border/70",
            button {
                r#type: "button",
                class: "w-full flex items-center justify-between text-left group cursor-pointer",
                onclick: move |_| is_expanded.set(!expanded),
                div { class: "flex items-center gap-2",
                    GitMergeIcon { class: "w-4.5 h-4.5 text-muted-foreground".to_string() }
                    h4 { class: "text-sm font-semibold text-foreground", {tr("kb.merge_requests")} }
                    if *has_fetched.read() && pending_count > 0 {
                        span { class: "px-2 py-0.5 text-xs font-medium rounded-full bg-amber-500/12 text-amber-700 dark:text-amber-300",
                            "{pending_count} pending"
                        }
                    }
                }
                ChevronDownIcon {
                    class: if expanded {
                        "w-4.5 h-4.5 text-muted-foreground transition-transform".to_string()
                    } else {
                        "w-4.5 h-4.5 text-muted-foreground transition-transform -rotate-90".to_string()
                    },
                }
            }
            if expanded {
                div { class: "mt-4",
                    if *is_loading.read() {
                        div { class: "space-y-2 animate-pulse",
                            div { class: "h-20 bg-muted rounded-2xl" }
                            div { class: "h-20 bg-muted rounded-2xl" }
                        }
                    } else if requests.is_empty() {
                        div { class: "text-center py-6 text-sm text-muted-foreground",
                            p { "No merge requests yet." }
                        }
                    } else {
                        div { class: "space-y-3",
                            for request in requests.iter() {
                                MergeRequestCard {
                                    key: "{request.event_id}",
                                    request: request.clone(),
                                    decision: decs.get(&request.event_id).copied(),
                                    current_page: current_page.clone(),
                                    on_merged,
                                    on_decision: move |(mr_id, mark): (String, char)| {
                                        decisions.write().insert(mr_id, mark);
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DiffLineKind {
    Context,
    Added,
    Removed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DiffLine {
    kind: DiffLineKind,
    old_line: Option<usize>,
    new_line: Option<usize>,
    text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LineDiffResult {
    lines: Vec<DiffLine>,
    added: usize,
    removed: usize,
}

/// Bounded LCS line-by-line diff engine with common prefix/suffix trimming.
fn compute_line_diff(old_text: &str, new_text: &str) -> LineDiffResult {
    const MAX_DP_CELLS: usize = 250_000;
    let old_lines: Vec<&str> = if old_text.is_empty() {
        Vec::new()
    } else {
        old_text.lines().collect()
    };
    let new_lines: Vec<&str> = if new_text.is_empty() {
        Vec::new()
    } else {
        new_text.lines().collect()
    };

    let mut prefix = 0usize;
    while prefix < old_lines.len()
        && prefix < new_lines.len()
        && old_lines[prefix] == new_lines[prefix]
    {
        prefix += 1;
    }

    let mut suffix = 0usize;
    while suffix + prefix < old_lines.len()
        && suffix + prefix < new_lines.len()
        && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let mut result = Vec::with_capacity(old_lines.len().max(new_lines.len()));
    let mut added = 0usize;
    let mut removed = 0usize;

    for (idx, line) in old_lines.iter().enumerate().take(prefix) {
        result.push(DiffLine {
            kind: DiffLineKind::Context,
            old_line: Some(idx + 1),
            new_line: Some(idx + 1),
            text: (*line).to_string(),
        });
    }

    let old_mid = &old_lines[prefix..old_lines.len() - suffix];
    let new_mid = &new_lines[prefix..new_lines.len() - suffix];
    let m = old_mid.len();
    let n = new_mid.len();

    if m == 0 {
        for (j, line) in new_mid.iter().enumerate() {
            added += 1;
            result.push(DiffLine {
                kind: DiffLineKind::Added,
                old_line: None,
                new_line: Some(prefix + j + 1),
                text: (*line).to_string(),
            });
        }
    } else if n == 0 {
        for (i, line) in old_mid.iter().enumerate() {
            removed += 1;
            result.push(DiffLine {
                kind: DiffLineKind::Removed,
                old_line: Some(prefix + i + 1),
                new_line: None,
                text: (*line).to_string(),
            });
        }
    } else if m.saturating_mul(n) > MAX_DP_CELLS {
        for (i, line) in old_mid.iter().enumerate() {
            removed += 1;
            result.push(DiffLine {
                kind: DiffLineKind::Removed,
                old_line: Some(prefix + i + 1),
                new_line: None,
                text: (*line).to_string(),
            });
        }
        for (j, line) in new_mid.iter().enumerate() {
            added += 1;
            result.push(DiffLine {
                kind: DiffLineKind::Added,
                old_line: None,
                new_line: Some(prefix + j + 1),
                text: (*line).to_string(),
            });
        }
    } else {
        let cols = n + 1;
        let mut dp = vec![0u32; (m + 1) * cols];
        for i in (0..m).rev() {
            for j in (0..n).rev() {
                dp[i * cols + j] = if old_mid[i] == new_mid[j] {
                    dp[(i + 1) * cols + (j + 1)] + 1
                } else {
                    dp[(i + 1) * cols + j].max(dp[i * cols + (j + 1)])
                };
            }
        }
        let mut i = 0usize;
        let mut j = 0usize;
        while i < m && j < n {
            if old_mid[i] == new_mid[j] {
                result.push(DiffLine {
                    kind: DiffLineKind::Context,
                    old_line: Some(prefix + i + 1),
                    new_line: Some(prefix + j + 1),
                    text: old_mid[i].to_string(),
                });
                i += 1;
                j += 1;
            } else if dp[(i + 1) * cols + j] >= dp[i * cols + (j + 1)] {
                removed += 1;
                result.push(DiffLine {
                    kind: DiffLineKind::Removed,
                    old_line: Some(prefix + i + 1),
                    new_line: None,
                    text: old_mid[i].to_string(),
                });
                i += 1;
            } else {
                added += 1;
                result.push(DiffLine {
                    kind: DiffLineKind::Added,
                    old_line: None,
                    new_line: Some(prefix + j + 1),
                    text: new_mid[j].to_string(),
                });
                j += 1;
            }
        }
        while i < m {
            removed += 1;
            result.push(DiffLine {
                kind: DiffLineKind::Removed,
                old_line: Some(prefix + i + 1),
                new_line: None,
                text: old_mid[i].to_string(),
            });
            i += 1;
        }
        while j < n {
            added += 1;
            result.push(DiffLine {
                kind: DiffLineKind::Added,
                old_line: None,
                new_line: Some(prefix + j + 1),
                text: new_mid[j].to_string(),
            });
            j += 1;
        }
    }

    let old_suffix_start = old_lines.len() - suffix;
    let new_suffix_start = new_lines.len() - suffix;
    for k in 0..suffix {
        result.push(DiffLine {
            kind: DiffLineKind::Context,
            old_line: Some(old_suffix_start + k + 1),
            new_line: Some(new_suffix_start + k + 1),
            text: old_lines[old_suffix_start + k].to_string(),
        });
    }

    LineDiffResult {
        lines: result,
        added,
        removed,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct MergeConflictWarning {
    summary: String,
    detail: String,
}

fn detect_merge_conflict(
    current_event_id: &str,
    current_created_at: u64,
    base_version_id: Option<&str>,
    fork_base_created_at: Option<u64>,
    request_created_at: u64,
) -> Option<MergeConflictWarning> {
    let base_id = base_version_id.map(str::trim).filter(|s| !s.is_empty());
    let base_differs =
        base_id.is_some_and(|b| !b.eq_ignore_ascii_case(current_event_id.trim()));
    let newer_than_fork_base =
        fork_base_created_at.is_some_and(|base_ts| current_created_at > base_ts);
    let newer_than_request =
        base_id.is_none() && fork_base_created_at.is_none() && current_created_at > request_created_at;

    if base_differs || newer_than_fork_base {
        let detail = if base_differs && newer_than_fork_base {
            "The current page was updated after this fork's base revision. Review the line diff and reconcile any concurrent edits in the editable merge buffer below before publishing.".to_string()
        } else if base_differs {
            "This merge request was forked from a different revision than your current page. Review the diff and adjust the merge buffer below so concurrent edits are preserved.".to_string()
        } else {
            "The current page has a newer timestamp than the fork base revision. Review and reconcile the merge buffer below before publishing.".to_string()
        };
        Some(MergeConflictWarning {
            summary: "Concurrent edit detected — base revision diverged".to_string(),
            detail,
        })
    } else if newer_than_request {
        Some(MergeConflictWarning {
            summary: "Current page was updated after this merge request".to_string(),
            detail: "No fork base revision tag was provided, and your current page is newer than this merge request. Review the editable merge buffer below before publishing.".to_string(),
        })
    } else {
        None
    }
}

#[component]
fn MergeRequestCard(
    request: WikiMergeRequest,
    decision: Option<char>,
    current_page: CachedWikiPage,
    on_merged: Callback<CachedWikiPage>,
    on_decision: Callback<(String, char)>,
) -> Element {
    let toast = consume_toast();
    let requester_profile = profiles::get_profile_tracked(&request.pubkey);
    let requester_name = requester_profile
        .as_ref()
        .and_then(profiles::display_name_or_name)
        .unwrap_or_else(|| format_npub_short(&request.pubkey));
    let requester_picture = requester_profile.as_ref().and_then(|p| p.picture.clone());
    let time_ago = format_relative_time_ex(
        nostr::types::time::Timestamp::from(request.created_at),
        true,
        true,
    );

    let mut show_diff_modal = use_signal(|| false);
    let mut source_event = use_signal(|| None::<NostrEvent>);
    let mut base_event_created_at = use_signal(|| None::<u64>);
    let mut merge_buffer = use_signal(String::new);
    let mut buffer_seeded = use_signal(|| false);
    let mut loading_source = use_signal(|| false);
    let mut source_error = use_signal(|| None::<String>);
    let mut busy = use_signal(|| false);

    let req_for_diff = request.clone();
    let open_review_modal = move || {
        show_diff_modal.set(true);
        if source_event.peek().is_some() || *loading_source.peek() {
            return;
        }
        let source_id = req_for_diff.source_event_id.clone();
        let base_id = req_for_diff.base_version.clone();
        loading_source.set(true);
        source_error.set(None);
        spawn(async move {
            match wiki_store::fetch_wiki_source_event(&source_id).await {
                Ok(Some(ev)) => {
                    if !*buffer_seeded.peek() {
                        merge_buffer.set(ev.content.clone());
                        buffer_seeded.set(true);
                    }
                    source_event.set(Some(ev));
                }
                Ok(None) => source_error
                    .set(Some("Source fork event could not be found on relays.".to_string())),
                Err(e) => source_error.set(Some(e)),
            }
            if let Some(ref base_hex) = base_id
                && !base_hex.trim().is_empty()
                && let Ok(Some(base_ev)) = wiki_store::fetch_wiki_source_event(base_hex).await
            {
                base_event_created_at.set(Some(base_ev.created_at.as_secs()));
            }
            loading_source.set(false);
        });
    };

    let req_for_accept = request.clone();
    let page_for_accept = current_page.clone();
    let mut trigger_accept_modal = move || {
        if *busy.peek() {
            return;
        }
        let req = req_for_accept.clone();
        let page = page_for_accept.clone();
        let cached_source = source_event.peek().clone();
        let reviewed_content = merge_buffer.peek().clone();
        if reviewed_content.trim().is_empty() {
            toast.error(
                "Merge buffer is empty".to_string(),
                ToastOptions::new().duration(Duration::from_secs(4)),
            );
            return;
        }
        busy.set(true);
        spawn(async move {
            let resolved_source = match cached_source {
                Some(ev) => Ok(ev),
                None => match wiki_store::fetch_wiki_source_event(&req.source_event_id).await {
                    Ok(Some(ev)) => {
                        source_event.set(Some(ev.clone()));
                        Ok(ev)
                    }
                    Ok(None) => Err("Source fork event could not be found on relays.".to_string()),
                    Err(e) => Err(e),
                },
            };
            match resolved_source {
                Ok(ev) => match wiki_store::accept_wiki_merge_request_with_content(
                    &page,
                    &req,
                    &ev,
                    Some(&reviewed_content),
                )
                .await
                {
                    Ok(updated) => {
                        show_diff_modal.set(false);
                        on_merged.call(updated);
                        on_decision.call((req.event_id.clone(), '+'));
                        toast.success(
                            "Merge request accepted".to_string(),
                            ToastOptions::new()
                                .description("Published reviewed merge buffer and + reaction.")
                                .duration(Duration::from_secs(4)),
                        );
                    }
                    Err(e) => toast.error(
                        "Merge failed".to_string(),
                        ToastOptions::new()
                            .description(e)
                            .duration(Duration::from_secs(6)),
                    ),
                },
                Err(e) => toast.error(
                    "Cannot load fork".to_string(),
                    ToastOptions::new()
                        .description(e)
                        .duration(Duration::from_secs(6)),
                ),
            }
            busy.set(false);
        });
    };

    let req_for_reject = request.clone();
    let handle_reject = move |_| {
        if *busy.peek() {
            return;
        }
        let req = req_for_reject.clone();
        busy.set(true);
        spawn(async move {
            match wiki_store::reject_wiki_merge_request(&req).await {
                Ok(_) => {
                    on_decision.call((req.event_id.clone(), '-'));
                    toast.info(
                        "Merge request rejected".to_string(),
                        ToastOptions::new()
                            .description("Published NIP-25 - reaction on the merge request.")
                            .duration(Duration::from_secs(3)),
                    );
                }
                Err(e) => toast.error(
                    format!("Reject failed: {e}"),
                    ToastOptions::new().duration(Duration::from_secs(5)),
                ),
            }
            busy.set(false);
        });
    };

    let is_busy = *busy.read();
    let current_event_id_hex = current_page.event.id.to_hex();
    let conflict_warning = detect_merge_conflict(
        &current_event_id_hex,
        current_page.article.created_at,
        request.base_version.as_deref(),
        *base_event_created_at.read(),
        request.created_at,
    );
    let mut open_review_btn = open_review_modal.clone();
    let mut open_diff_btn = open_review_modal;

    rsx! {
        div { class: "p-4 bg-card rounded-2xl border border-border/60 shadow-xs space-y-3",
            div { class: "flex items-start gap-3",
                UserAvatar {
                    picture: requester_picture,
                    name: requester_name.clone(),
                    class: "w-9 h-9 rounded-full shrink-0".to_string(),
                    author_pubkey: Some(request.pubkey.clone()),
                }
                div { class: "flex-1 min-w-0",
                    div { class: "flex items-center gap-2 flex-wrap",
                        span { class: "text-sm font-semibold text-foreground truncate", "{requester_name}" }
                        WotAuthorCue { author_pubkey: request.pubkey.clone() }
                        span { class: "text-xs text-muted-foreground", "• {time_ago}" }
                        if decision == Some('+') {
                            span { class: "px-2 py-0.5 rounded-full text-[11px] font-medium bg-emerald-500/12 text-emerald-700 dark:text-emerald-300",
                                "Accepted"
                            }
                        } else if decision == Some('-') {
                            span { class: "px-2 py-0.5 rounded-full text-[11px] font-medium bg-rose-500/12 text-rose-700 dark:text-rose-300",
                                "Rejected"
                            }
                        } else if conflict_warning.is_some() {
                            span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[11px] font-medium bg-amber-500/12 text-amber-700 dark:text-amber-300",
                                AlertTriangleIcon { class: "w-3 h-3".to_string() }
                                "Base diverged"
                            }
                        }
                    }
                    if !request.content.trim().is_empty() {
                        p { class: "text-sm text-muted-foreground mt-1", "{request.content}" }
                    }
                }
            }
            div { class: "flex items-center gap-2 pt-2 border-t border-border/50 flex-wrap",
                if decision.is_none() {
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 text-xs font-medium bg-primary text-primary-foreground rounded-full hover:bg-primary/90 disabled:opacity-50 transition cursor-pointer",
                        disabled: is_busy,
                        onclick: move |_| open_review_btn(),
                        GitMergeIcon { class: "w-3.5 h-3.5".to_string() }
                        "Review & Merge"
                    }
                } else {
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 text-xs font-medium bg-muted/70 text-foreground rounded-full hover:bg-accent transition cursor-pointer",
                        onclick: move |_| open_diff_btn(),
                        {tr("kb.view_diff")}
                    }
                }
                if decision.is_none() {
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 text-xs font-medium text-destructive hover:bg-destructive/10 rounded-full transition ml-auto disabled:opacity-50 cursor-pointer",
                        disabled: is_busy,
                        onclick: handle_reject,
                        XIcon { class: "w-3.5 h-3.5".to_string() }
                        "Reject"
                    }
                }
            }
            if *show_diff_modal.read() {
                Modal {
                    open: show_diff_modal,
                    on_close: move |_| show_diff_modal.set(false),
                    title: Some(format!("Review & Merge Changes from {requester_name}")),
                    size: Some(ModalSize::Xl),
                    div { class: "p-4 space-y-4 max-h-[82vh] overflow-y-auto scrollbar-styled",
                        if let Some(ref warn) = conflict_warning {
                            div { class: "p-3.5 rounded-xl bg-amber-500/12 border border-amber-500/35 flex items-start gap-2.5 text-sm",
                                AlertTriangleIcon { class: "w-4.5 h-4.5 text-amber-600 dark:text-amber-400 shrink-0 mt-0.5".to_string() }
                                div { class: "space-y-0.5 min-w-0",
                                    p { class: "font-semibold text-amber-800 dark:text-amber-200", "{warn.summary}" }
                                    p { class: "text-xs text-amber-800/90 dark:text-amber-200/90 leading-relaxed", "{warn.detail}" }
                                }
                            }
                        }
                        if *loading_source.read() {
                            div { class: "h-40 bg-muted rounded-xl animate-pulse" }
                        } else if let Some(ref err) = *source_error.read() {
                            div { class: "p-4 rounded-xl bg-destructive/10 text-destructive text-sm", "{err}" }
                        } else if let Some(ref proposed) = *source_event.read() {
                            {
                                let diff = compute_line_diff(&current_page.article.content, &proposed.content);
                                let buffer_val = merge_buffer.read().clone();
                                let buffer_diff = compute_line_diff(&current_page.article.content, &buffer_val);
                                let proposed_content_reset = proposed.content.clone();
                                let current_content_reset = current_page.article.content.clone();
                                rsx! {
                                    div { class: "space-y-2",
                                        div { class: "flex items-center justify-between gap-2 flex-wrap",
                                            h5 { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                                                "Line Diff (Current → Proposed)"
                                            }
                                            div { class: "flex items-center gap-1.5 text-xs font-mono",
                                                span { class: "px-2 py-0.5 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 font-semibold",
                                                    "+{diff.added}"
                                                }
                                                span { class: "px-2 py-0.5 rounded-full bg-rose-500/12 text-rose-700 dark:text-rose-300 font-semibold",
                                                    "-{diff.removed}"
                                                }
                                                span { class: "text-muted-foreground", "lines" }
                                            }
                                        }
                                        div { class: "rounded-xl border border-border overflow-hidden bg-background",
                                            div { class: "max-h-72 overflow-y-auto scrollbar-styled font-mono text-xs divide-y divide-border/30",
                                                if diff.lines.is_empty() {
                                                    div { class: "p-4 text-center text-muted-foreground", "Both versions are empty." }
                                                } else {
                                                    for (idx, line) in diff.lines.iter().enumerate() {
                                                        {
                                                            let (row_cls, prefix_ch) = match line.kind {
                                                                DiffLineKind::Added => (
                                                                    "bg-emerald-500/12 text-emerald-900 dark:text-emerald-200",
                                                                    "+",
                                                                ),
                                                                DiffLineKind::Removed => (
                                                                    "bg-rose-500/12 text-rose-900 dark:text-rose-200",
                                                                    "-",
                                                                ),
                                                                DiffLineKind::Context => (
                                                                    "text-muted-foreground",
                                                                    " ",
                                                                ),
                                                            };
                                                            let old_no = line.old_line.map(|n| n.to_string()).unwrap_or_default();
                                                            let new_no = line.new_line.map(|n| n.to_string()).unwrap_or_default();
                                                            rsx! {
                                                                div {
                                                                    key: "diff-line-{idx}",
                                                                    class: "flex items-start gap-2 px-2.5 py-0.5 leading-5 {row_cls}",
                                                                    span { class: "w-8 shrink-0 text-right opacity-55 select-none tabular-nums", "{old_no}" }
                                                                    span { class: "w-8 shrink-0 text-right opacity-55 select-none tabular-nums", "{new_no}" }
                                                                    span { class: "w-3 shrink-0 font-bold select-none", "{prefix_ch}" }
                                                                    span { class: "whitespace-pre-wrap break-words flex-1 min-w-0", "{line.text}" }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }

                                    if decision.is_none() {
                                        div { class: "space-y-2 pt-2 border-t border-border/60",
                                            div { class: "flex items-center justify-between gap-2 flex-wrap",
                                                div { class: "space-y-0.5",
                                                    h5 { class: "text-xs font-semibold uppercase tracking-wide text-foreground",
                                                        "Editable Merge Buffer"
                                                    }
                                                    p { class: "text-[11px] text-muted-foreground",
                                                        "Adjust the final merged text before publishing (+{buffer_diff.added} / -{buffer_diff.removed} vs current)."
                                                    }
                                                }
                                                div { class: "flex items-center gap-1.5",
                                                    button {
                                                        r#type: "button",
                                                        class: "px-2.5 py-1 rounded-lg text-xs font-medium bg-muted/70 text-foreground hover:bg-accent transition cursor-pointer",
                                                        onclick: move |_| merge_buffer.set(proposed_content_reset.clone()),
                                                        "Reset to Proposed"
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        class: "px-2.5 py-1 rounded-lg text-xs font-medium border border-border text-foreground hover:bg-accent transition cursor-pointer",
                                                        onclick: move |_| merge_buffer.set(current_content_reset.clone()),
                                                        "Load Current"
                                                    }
                                                }
                                            }
                                            textarea {
                                                class: "w-full min-h-[200px] p-3 rounded-xl bg-background border border-border text-xs font-mono leading-relaxed focus:outline-hidden focus:ring-2 focus:ring-primary/50 resize-y",
                                                value: "{merge_buffer}",
                                                oninput: move |e| merge_buffer.set(e.value()),
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        div { class: "flex items-center justify-end gap-2 pt-3 border-t border-border",
                            button {
                                r#type: "button",
                                class: "px-3.5 py-1.5 text-sm rounded-full hover:bg-accent transition cursor-pointer",
                                onclick: move |_| show_diff_modal.set(false),
                                "Close"
                            }
                            if decision.is_none() {
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1.5 px-4 py-1.5 text-sm bg-primary text-primary-foreground rounded-full hover:bg-primary/90 disabled:opacity-50 transition cursor-pointer",
                                    disabled: is_busy
                                        || source_event.read().is_none()
                                        || merge_buffer.read().trim().is_empty(),
                                    onclick: move |_| trigger_accept_modal(),
                                    CheckIcon { class: "w-4 h-4".to_string() }
                                    if is_busy { "Merging…" } else { "Accept & Publish" }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_diff_handles_empty_and_identical_inputs() {
        let both_empty = compute_line_diff("", "");
        assert!(both_empty.lines.is_empty());
        assert_eq!(both_empty.added, 0);
        assert_eq!(both_empty.removed, 0);

        let added_only = compute_line_diff("", "alpha\nbeta");
        assert_eq!(added_only.added, 2);
        assert_eq!(added_only.removed, 0);
        assert!(added_only.lines.iter().all(|l| l.kind == DiffLineKind::Added));

        let removed_only = compute_line_diff("alpha\nbeta", "");
        assert_eq!(removed_only.added, 0);
        assert_eq!(removed_only.removed, 2);
        assert!(removed_only.lines.iter().all(|l| l.kind == DiffLineKind::Removed));

        let identical = compute_line_diff("one\ntwo\nthree", "one\ntwo\nthree");
        assert_eq!(identical.added, 0);
        assert_eq!(identical.removed, 0);
        assert_eq!(identical.lines.len(), 3);
        assert!(identical.lines.iter().all(|l| l.kind == DiffLineKind::Context));
    }

    #[test]
    fn line_diff_detects_insertions_deletions_and_context() {
        let old = "# Title\n\nFirst paragraph.\nOld sentence.\nFooter.";
        let new = "# Title\n\nFirst paragraph.\nUpdated sentence.\nExtra line.\nFooter.";
        let diff = compute_line_diff(old, new);
        assert_eq!(diff.removed, 1);
        assert_eq!(diff.added, 2);
        assert!(diff.lines.iter().any(|l| {
            l.kind == DiffLineKind::Removed && l.text == "Old sentence." && l.old_line == Some(4)
        }));
        assert!(diff.lines.iter().any(|l| {
            l.kind == DiffLineKind::Added && l.text == "Updated sentence." && l.new_line == Some(4)
        }));
        assert!(diff.lines.iter().any(|l| {
            l.kind == DiffLineKind::Added && l.text == "Extra line." && l.new_line == Some(5)
        }));
        assert_eq!(diff.lines.first().unwrap().kind, DiffLineKind::Context);
        assert_eq!(diff.lines.last().unwrap().kind, DiffLineKind::Context);
    }

    #[test]
    fn merge_conflict_detects_diverged_base_and_newer_current_page() {
        // Matching base event ID and equal timestamp -> clean merge.
        assert!(detect_merge_conflict("aaaa", 1_000, Some("aaaa"), Some(1_000), 1_050).is_none());

        // Diverged base event ID -> conflict warning.
        let id_mismatch = detect_merge_conflict("bbbb", 1_000, Some("aaaa"), Some(1_000), 1_050);
        assert!(id_mismatch.is_some());

        // Current page newer than fork base timestamp -> conflict warning.
        let newer_base = detect_merge_conflict("aaaa", 1_200, Some("aaaa"), Some(1_000), 1_050);
        assert!(newer_base.is_some());

        // Missing base version + current page edited after MR created -> conflict warning.
        let newer_no_base = detect_merge_conflict("aaaa", 1_200, None, None, 1_050);
        assert!(newer_no_base.is_some());
    }
}
