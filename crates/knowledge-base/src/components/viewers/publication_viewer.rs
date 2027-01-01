//! Publication Detail Viewer — NKBIP-01 (`kind 30040` index + `kind 30041`/mixed leaves)
//!
//! Features:
//! - 52px frosted sticky header + `min-h-dynamic-screen pb-mobile-shell sm:pb-safe-player`
//! - Progressive lazy loading (`fetch_publication_root` mounts immediately; active chapter
//!   hydrates on demand + next 2 chapters prefetch in background via `fetch_sections_batch`)
//! - Chapter-by-Chapter default + NBIP-03 synced `PublicationReadingFlow::{Chapters, Continuous}`
//!   toggle inside `ArticleDisplayModal { show_reading_flow: true }`
//! - Honors NKBIP-01 4th-element `event_id` pinning & `auto-update` (`no`/`ask`/`yes`)
//! - Distraction-free book reading: Discussion & Highlights default-collapsed (1-tap toggle)
//! - Author trust header, NKBIP-01 Info/External-IDs drawer, NKBIP-04 Bookshelf button,
//!   `Ask AI` (`QuickAiDrawer` `AiContextKind::Publication`), cross-platform `PublicationDownloadMenu`,
//!   NKBIP-02 `RelatedEmbeddingsPanel`, `SectionOutline` (`on_headings_ready` + `ArticleTocList`).
use crate::components::content_menu::{ContentMenu, ContentMenuType};
use crate::components::icons::{
    AlertTriangleIcon, ArrowLeftIcon, BookOpenIcon, BookmarkIcon, CheckIcon, CopyIcon,
    ExternalLinkIcon, InfoIcon, Link2Icon, ListIcon, MessageCircleIcon, PenSquareIcon, RefreshIcon,
    ShareIcon, ZapIcon,
};
#[cfg(feature = "ai_chat")]
use crate::components::icons::SparklesIcon;
#[cfg(feature = "ai_chat")]
use nostrblue_core::lifecycle::{
    open_quick_ai_payload as open_quick_ai, AiContextKind, AiQuickPrompt,
    QuickAiPayload as AiContextPayload,
};
use crate::components::viewers::article_viewer::display_modal::{
    article_measure_class, article_prose_classes, article_prose_style, article_surface_class,
    ArticleDisplayModal,
};
use crate::components::{
    CitationMetadata, CoordinateCommentsSection, EventReactionButton, Nip05Badge,
    NoteFollowReportBanner, PinSaveButton, ProfileTrustBadge, ProfileTrustSheet,
    PublicationDownloadMenu, PublicationProgress, PublicationSectionContent,
    PublicationSectionSkeleton, PublicationTocDynamic, PublicationTocHorizontal,
    PublicationTocSkeleton, RelatedEmbeddingsPanel, ReplyComposer, SectionMetadata,
    SectionNavigation, SectionOutline, ShareModal, ShareTarget, Sheet, SheetContent, SheetHeader,
    SheetSide, SheetTitle, UserAvatar, WotAuthorCue, ZapModal,
};
use crate::hooks::{use_mute_block_cache, use_stale_guard};
use crate::stores::publication_store::{self, PublicationSection, PublicationTree};
use crate::stores::settings_store::{AppSettingsStoreExt, PublicationReadingFlow, SETTINGS};
use crate::stores::{auth_store, directory_store, nostr_client, profiles};
use crate::utils::asciidoc::copy_formatted_content;
use crate::utils::format::format_npub_short;
use crate::utils::is_valid_http_url;
use crate::utils::markdown::{ArticleHeading, ArticleHighlightSpan};
use crate::utils::nip84::{self, Highlight, HighlightColor};
use crate::utils::nkbip08::extract_book_wikilinks;
use crate::utils::time::format_relative_time_ex;
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostr::event::Event as NostrEvent;
use nostr_sdk::prelude::Coordinate;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

const CONTINUOUS_BATCH_SIZE: usize = 3;

#[component]
pub fn PublicationViewer(naddr: String) -> Element {
    let nav = use_navigator();
    let toast = consume_toast();

    let mut loading = use_signal(|| true);
    let mut tree = use_signal(|| None::<PublicationTree>);
    let mut selected_section = use_signal(|| None::<String>);
    let mut current_toc_parent = use_signal(|| None::<PublicationSection>);
    let mut error = use_signal(|| None::<String>);
    let mut section_errors = use_signal(HashMap::<String, String>::new);
    let mut section_loading = use_signal(HashSet::<String>::new);

    // Reader Kit & UI sheets/modals.
    let mut headings = use_signal(Vec::<ArticleHeading>::new);
    let mut citation_count = use_signal(|| 0usize);
    let mut copied = use_signal(|| false);
    let mut show_display_modal = use_signal(|| false);
    let mut show_share_modal = use_signal(|| false);
    let mut show_info_sheet = use_signal(|| false);
    let mut show_mobile_toc = use_signal(|| false);
    let mut show_zap_modal = use_signal(|| false);
    let mut show_trust_sheet = use_signal(|| false);
    let mut show_social_panel = use_signal(|| false);
    let mut show_comment_composer = use_signal(|| false);
    let mut shelf_busy = use_signal(|| false);
    let mut continuous_visible = use_signal(|| CONTINUOUS_BATCH_SIZE);
    let mut continuous_attempted = use_signal(HashSet::<String>::new);
    let mut continuous_retry_tick = use_signal(|| 0u64);
    let mut highlights = use_signal(Vec::<Highlight>::new);
    let trust_ore_stats = use_signal(|| None);

    let load_guard = use_stale_guard();
    let sec_guard = use_stale_guard();
    let continuous_guard = use_stale_guard();
    let hl_guard = use_stale_guard();

    let (cached_muted_posts, cached_blocked_users, cached_muted_words) = use_mute_block_cache();
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let current_user_pk = auth_store::AUTH_STATE.read().pubkey.clone();
    let reader_prefs = SETTINGS.resolve().articles().cloned();
    let reading_flow = reader_prefs.publication_reading_flow;
    let client_init = *nostr_client::CLIENT_INITIALIZED.read();

    // 1. Progressive root load: mounts reader immediately once kind `30040` arrives!
    use_effect(use_reactive((&naddr, &client_init), move |(addr, init)| {
        if !init {
            return;
        }
        let stamp = load_guard.bump();
        sec_guard.bump();
        continuous_guard.bump();
        tree.set(None);
        selected_section.set(None);
        current_toc_parent.set(None);
        error.set(None);
        section_errors.write().clear();
        section_loading.write().clear();
        continuous_attempted.write().clear();
        headings.set(Vec::new());
        citation_count.set(0);
        continuous_visible.set(CONTINUOUS_BATCH_SIZE);
        loading.set(true);

        spawn(async move {
            match publication_store::fetch_publication_root(&addr).await {
                Ok(root_tree) => {
                    if load_guard.is_stale(stamp) {
                        return;
                    }
                    let first_addr = root_tree
                        .root
                        .section_addresses
                        .first()
                        .map(|r| r.address.clone());
                    let auto_upd = root_tree.root.auto_update;
                    let root_seen_on = root_tree.root.seen_on.clone();
                    let root_author_hex = root_tree.root.event.pubkey.to_hex();
                    let initial_refs: Vec<_> = root_tree
                        .root
                        .section_addresses
                        .iter()
                        .take(CONTINUOUS_BATCH_SIZE)
                        .cloned()
                        .collect();
                    tree.set(Some(root_tree));
                    selected_section.set(first_addr);
                    loading.set(false);

                    // Non-blocking batched hydration of the opening chapters.
                    if !initial_refs.is_empty()
                        && let Ok(loaded) = publication_store::fetch_sections_batch_with_fallback(
                            &initial_refs,
                            auto_upd,
                            &root_seen_on,
                            Some(&root_author_hex),
                        )
                        .await
                        && !load_guard.is_stale(stamp)
                    {
                        let mut guard_tree = tree.write();
                        if let Some(ref mut t) = *guard_tree {
                            for sec in loaded {
                                t.resolve_section(sec);
                            }
                        }
                    }
                }
                Err(e) => {
                    if !load_guard.is_stale(stamp) {
                        error.set(Some(e));
                        loading.set(false);
                    }
                }
            }
        });
    }));

    // 2. Lazy fetch active section + background prefetch next 2 sections (eliminates infinite loop).
    let sel_for_effect = selected_section.read().clone();
    let tree_rev = tree.read().as_ref().map(|t| (t.root.event.id, t.revision));
    use_effect(use_reactive(
        (&sel_for_effect, &tree_rev),
        move |(sel_opt, _)| {
            let Some(addr) = sel_opt else {
                return;
            };
            let Some(t_snap) = tree.peek().clone() else {
                return;
            };
            let already_resolved = t_snap.sections.contains_key(&addr);
            let is_busy = section_loading.peek().contains(&addr);
            let has_err = section_errors.peek().contains_key(&addr);
            let auto_upd = t_snap.root.auto_update;

            // Fetch active section if missing.
            if !already_resolved && !is_busy && !has_err {
                let sref = t_snap.find_section_ref(&addr).unwrap_or(
                    publication_store::SectionReference {
                        address: addr.clone(),
                        relay_hint: None,
                        event_id: None,
                    },
                );
                let token = sec_guard.bump();
                section_loading.write().insert(addr.clone());
                let addr_c = addr.clone();
                let parent_seen_on = t_snap.parent_seen_on_for(&addr);
                let root_author_hex = t_snap.root.event.pubkey.to_hex();
                spawn(async move {
                    match publication_store::fetch_single_section_with_fallback(
                        &sref,
                        auto_upd,
                        false,
                        &parent_seen_on,
                        Some(&root_author_hex),
                    )
                    .await
                    {
                        Ok(Some(sec)) => {
                            let resolved_a_tag = sec.a_tag.clone();
                            {
                                let mut guard_tree = tree.write();
                                if let Some(ref mut t) = *guard_tree {
                                    t.resolve_section(sec);
                                }
                            }
                            if !sec_guard.is_stale(token) && selected_section.peek().as_deref() == Some(addr_c.as_str()) {
                                // Normalize raw event_id selection to canonical a_tag once resolved!
                                if resolved_a_tag != addr_c {
                                    selected_section.set(Some(resolved_a_tag));
                                }
                            }
                            section_errors.write().remove(&addr_c);
                        }
                        Ok(None) => {
                            section_errors
                                .write()
                                .insert(addr_c.clone(), "Section not found on relays".to_string());
                        }
                        Err(e) => {
                            section_errors.write().insert(addr_c.clone(), e);
                        }
                    }
                    section_loading.write().remove(&addr_c);
                });
            }

            // Background prefetch of next 2 chapters in reading order.
            let ordered = t_snap.ordered_reading_addresses();
            if let Some(pos) = ordered.iter().position(|a| a == &addr) {
                let prefetch_refs: Vec<_> = ordered
                    .iter()
                    .skip(pos + 1)
                    .take(2)
                    .filter(|next_a| {
                        !t_snap.sections.contains_key(*next_a)
                            && !section_loading.peek().contains(*next_a)
                    })
                    .map(|next_a| {
                        t_snap.find_section_ref(next_a).unwrap_or(
                            publication_store::SectionReference {
                                address: next_a.clone(),
                                relay_hint: None,
                                event_id: None,
                            },
                        )
                    })
                    .collect();
                if !prefetch_refs.is_empty() {
                    let load_token = load_guard.current();
                    let parent_seen_on = t_snap.root.seen_on.clone();
                    let root_author_hex = t_snap.root.event.pubkey.to_hex();
                    spawn(async move {
                        if let Ok(prefetched) = publication_store::fetch_sections_batch_with_fallback(
                            &prefetch_refs,
                            auto_upd,
                            &parent_seen_on,
                            Some(&root_author_hex),
                        )
                        .await
                            && !load_guard.is_stale(load_token)
                            && !prefetched.is_empty()
                        {
                            let mut guard_tree = tree.write();
                            if let Some(ref mut t) = *guard_tree {
                                for sec in prefetched {
                                    t.resolve_section(sec);
                                }
                            }
                        }
                    });
                }
            }
        },
    ));

    // 3. Continuous mode progressive batch loader: hydrate visible window on demand without looping.
    let vis_count = *continuous_visible.read();
    let cont_retry = *continuous_retry_tick.read();
    use_effect(use_reactive(
        (&reading_flow, &vis_count, &tree_rev, &cont_retry),
        move |(flow, count, _, _)| {
            if flow != PublicationReadingFlow::Continuous {
                return;
            }
            let Some(t_snap) = tree.peek().clone() else {
                return;
            };
            let ordered = t_snap.ordered_reading_addresses();
            let missing: Vec<_> = ordered
                .into_iter()
                .take(count)
                .filter(|a| {
                    !t_snap.sections.contains_key(a)
                        && !section_loading.peek().contains(a)
                        && !section_errors.peek().contains_key(a)
                        && !continuous_attempted.peek().contains(a)
                })
                .map(|a| {
                    t_snap.find_section_ref(&a).unwrap_or(
                        publication_store::SectionReference {
                            address: a,
                            relay_hint: None,
                            event_id: None,
                        },
                    )
                })
                .collect();
            if missing.is_empty() {
                return;
            }
            let missing_addrs: Vec<String> = missing.iter().map(|r| r.address.clone()).collect();
            {
                let mut attempted = continuous_attempted.write();
                let mut loading_set = section_loading.write();
                for addr in &missing_addrs {
                    attempted.insert(addr.clone());
                    loading_set.insert(addr.clone());
                }
            }
            let load_token = load_guard.current();
            let cont_token = continuous_guard.current();
            let auto_upd = t_snap.root.auto_update;
            let parent_seen_on = t_snap.root.seen_on.clone();
            let root_author_hex = t_snap.root.event.pubkey.to_hex();
            spawn(async move {
                let res = publication_store::fetch_sections_batch_with_fallback(
                    &missing,
                    auto_upd,
                    &parent_seen_on,
                    Some(&root_author_hex),
                )
                .await;
                if continuous_guard.is_stale(cont_token) || load_guard.is_stale(load_token) {
                    return;
                }
                {
                    let mut loading_set = section_loading.write();
                    for addr in &missing_addrs {
                        loading_set.remove(addr);
                    }
                }
                match res {
                    Ok(loaded) => {
                        if !loaded.is_empty() {
                            let mut guard_tree = tree.write();
                            if let Some(ref mut t) = *guard_tree {
                                for sec in loaded {
                                    t.resolve_section(sec);
                                }
                            }
                        }
                        let resolved_snapshot = tree.peek().clone();
                        let mut errs = section_errors.write();
                        for addr in &missing_addrs {
                            let resolved = resolved_snapshot
                                .as_ref()
                                .is_some_and(|t| t.sections.contains_key(addr));
                            if resolved {
                                errs.remove(addr);
                            } else {
                                errs.insert(
                                    addr.clone(),
                                    "Section not found on relays".to_string(),
                                );
                            }
                        }
                    }
                    Err(e) => {
                        let mut errs = section_errors.write();
                        for addr in &missing_addrs {
                            errs.insert(addr.clone(), e.clone());
                        }
                    }
                }
            });
        },
    ));

    // 4. Fetch NIP-84 highlights for active section (or root book).
    let active_coord_for_hl = {
        let sel = selected_section.read().clone();
        let t_opt = tree.read();
        sel.and_then(|a| {
            t_opt
                .as_ref()
                .and_then(|t| t.sections.get(&a).map(|s| (s.a_tag.clone(), s.event.id.to_hex())))
        })
        .or_else(|| {
            t_opt
                .as_ref()
                .map(|t| (t.root.a_tag.clone(), t.root.event.id.to_hex()))
        })
    };
    use_effect(use_reactive(&active_coord_for_hl, move |target_opt| {
        let Some((coord, ev_id)) = target_opt else {
            highlights.set(Vec::new());
            return;
        };
        let token = hl_guard.bump();
        spawn(async move {
            if let Ok(list) = nip84::fetch_highlights_for_article(&coord, Some(&ev_id), 80).await
                && !hl_guard.is_stale(token)
            {
                highlights.set(list);
            }
        });
    }));

    // 5. NIP-22 comments scoped to root `30040` coordinate (lazily displayed when social panel toggled).
    let mut comment_count_sig = use_signal(|| 0usize);
    let mut pending_comment_reply = use_signal(|| None::<NostrEvent>);

    let current_section = use_memo(move || {
        let sel = selected_section.read().clone()?;
        tree.read().as_ref()?.sections.get(&sel).cloned()
    });

    let on_section_select = use_callback(move |address: String| {
        let maybe_parent = tree.peek().as_ref().and_then(|t| {
            let has_valid_children = t
                .nodes
                .get(&address)
                .is_some_and(|n| !n.is_leaf && !n.children.is_empty());
            if has_valid_children {
                t.sections.get(&address).cloned()
            } else {
                None
            }
        });
        if let Some(sec) = maybe_parent
            && sec.is_index
        {
            current_toc_parent.set(Some(sec));
        }
        headings.set(Vec::new());
        selected_section.set(Some(address));
        show_mobile_toc.set(false);
    });

    let on_toc_back = use_callback(move |()| {
        let cur_parent = current_toc_parent.peek().clone();
        if let Some(parent) = cur_parent {
            let grand = tree
                .peek()
                .as_ref()
                .and_then(|t| t.parent_section_of(&parent.a_tag));
            current_toc_parent.set(grand);
        }
    });

    let on_sections_resolved = use_callback(move |resolved: Vec<PublicationSection>| {
        let mut guard_tree = tree.write();
        if let Some(ref mut t) = *guard_tree {
            for s in resolved {
                t.resolve_section(s);
            }
        }
    });

    let on_citations_loaded = use_callback(move |meta: CitationMetadata| {
        citation_count.set(meta.count);
    });

    let on_headings_ready = use_callback(move |h: Vec<ArticleHeading>| {
        headings.set(h);
    });

    let nav_sections = use_memo(move || {
        let sel = selected_section.read().clone();
        let t_opt = tree.read().clone();
        if let (Some(addr), Some(t)) = (sel, t_opt) {
            let ordered = t.ordered_reading_addresses();
            if let Some(idx) = ordered.iter().position(|a| a == &addr) {
                let prev = if idx > 0 {
                    let p_addr = ordered[idx - 1].clone();
                    let p_title = t.title_for(&p_addr);
                    Some((p_addr, p_title))
                } else {
                    None
                };
                let next = if idx + 1 < ordered.len() {
                    let n_addr = ordered[idx + 1].clone();
                    let n_title = t.title_for(&n_addr);
                    Some((n_addr, n_title))
                } else {
                    None
                };
                return (prev, next);
            }
        }
        (None, None)
    });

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

    let surface_cls = article_surface_class(&reader_prefs);
    let measure_cls = article_measure_class(&reader_prefs);
    let prose_cls = article_prose_classes(&reader_prefs);
    let prose_style = article_prose_style(&reader_prefs);

    let go_back = move |_| {
        nav.push(crate::route_paths::publications_home());
    };

    let tree_opt = tree.read().clone();
    let active_sec = current_section.read().clone();

    rsx! {
        div { class: "min-h-dynamic-screen pb-mobile-shell sm:pb-safe-player flex flex-col {surface_cls}",
            // 52px frosted sticky header
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
                div { class: "h-[52px] px-3 sm:px-4 flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-1.5 min-w-0",
                        button {
                            r#type: "button",
                            aria_label: "Back to Publications",
                            class: "p-2 -ml-1 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition shrink-0 cursor-pointer",
                            onclick: go_back,
                            ArrowLeftIcon { class: "w-5 h-5".to_string() }
                        }
                        if tree_opt.is_some() {
                            button {
                                r#type: "button",
                                aria_label: "Open table of contents",
                                title: "Table of Contents",
                                class: "lg:hidden p-2 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition shrink-0 cursor-pointer",
                                onclick: move |_| show_mobile_toc.set(true),
                                ListIcon { class: "w-4.5 h-4.5".to_string() }
                            }
                        }
                        if let Some(ref pub_tree) = tree_opt {
                            div { class: "min-w-0",
                                h1 { class: "nb-font-editorial text-sm sm:text-base font-bold text-foreground truncate",
                                    "{pub_tree.root.title}"
                                }
                                if let Some(ref sec) = active_sec {
                                    p { class: "text-[11px] text-muted-foreground truncate hidden sm:block",
                                        "{sec.title}"
                                    }
                                }
                            }
                        }
                    }

                    // Right action cluster
                    div { class: "flex items-center gap-1 shrink-0",
                        if *citation_count.read() > 0 {
                            {
                                let count = *citation_count.read();
                                let suffix = if count == 1 { "" } else { "s" };
                                rsx! {
                                    span { class: "hidden md:inline-flex items-center gap-1 px-2.5 py-1 text-xs rounded-full bg-violet-500/12 text-violet-700 dark:text-violet-300 font-medium",
                                        BookmarkIcon { class: "w-3 h-3".to_string() }
                                        "{count} citation{suffix}"
                                    }
                                }
                            }
                        }

                        // Distraction-free Discussion & Highlights toggle (default OFF for books)
                        if tree_opt.is_some() {
                            {
                                let social_open = *show_social_panel.read();
                                let c_count = *comment_count_sig.read();
                                rsx! {
                                    button {
                                        r#type: "button",
                                        title: if social_open { "Hide discussion & highlights" } else { "Show discussion & highlights" },
                                        class: if social_open {
                                            "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-full text-xs font-medium bg-primary/12 text-primary border border-primary/25 transition cursor-pointer"
                                        } else {
                                            "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer"
                                        },
                                        onclick: move |_| show_social_panel.set(!social_open),
                                        MessageCircleIcon { class: "w-4 h-4".to_string() }
                                        if c_count > 0 {
                                            span { class: "tabular-nums", "{c_count}" }
                                        }
                                    }
                                }
                            }
                        }

                        // `Aa` Reading Display & Reading Flow (`Chapters | Continuous`) modal
                        button {
                            r#type: "button",
                            title: "Reading display & flow settings",
                            class: "px-2.5 py-1.5 rounded-full text-xs font-serif font-bold text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                            onclick: move |_| show_display_modal.set(true),
                            "Aa"
                        }

                        // `Ask AI` drawer trigger (`AiContextKind::Publication`)
                        if let Some(ref pub_tree) = tree_opt {
                            {
                                #[cfg(feature = "ai_chat")]
                                {
                                    let p_title = pub_tree.root.title.clone();
                                    let p_naddr = pub_tree.root.naddr.clone();
                                    let p_author = pub_tree.root.author.clone().unwrap_or_default();
                                    let sec_title = active_sec.as_ref().map(|s| s.title.clone());
                                    let body_text = active_sec
                                        .as_ref()
                                        .map(|s| s.content.clone())
                                        .or_else(|| pub_tree.root.summary.clone())
                                        .unwrap_or_default();
                                    rsx! {
                                        button {
                                            r#type: "button",
                                            title: "Ask AI about this publication",
                                            class: "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-full text-xs font-medium text-muted-foreground hover:text-primary hover:bg-primary/10 transition cursor-pointer",
                                            onclick: move |_| {
                                                let excerpt: String = body_text.chars().take(400).collect();
                                                let ctx_body: String = body_text.chars().take(12_000).collect();
                                                let subtitle = match &sec_title {
                                                    Some(st) => format!("NKBIP-01 Publication · {st}"),
                                                    None => "NKBIP-01 Publication".to_string(),
                                                };
                                                open_quick_ai(AiContextPayload {
                                                    kind: AiContextKind::Publication,
                                                    title: p_title.clone(),
                                                    subtitle: Some(subtitle),
                                                    excerpt,
                                                    system_context: format!(
                                                        "Publication: {p_title}\nAuthor: {p_author}\nChapter: {}\n\n{ctx_body}",
                                                        sec_title.as_deref().unwrap_or("(Index)"),
                                                    ),
                                                    source_path: Some(crate::route_paths::publication_detail(&p_naddr)),
                                                    suggested_prompts: vec![
                                                        AiQuickPrompt::new("Summarize chapter", "Summarize the main arguments and takeaways of this chapter."),
                                                        AiQuickPrompt::new("Key terms", "Explain any specialized terms, references, or concepts introduced in this passage."),
                                                        AiQuickPrompt::new("Discussion questions", "Suggest thoughtful study or discussion questions based on this section."),
                                                        AiQuickPrompt::new("Connect ideas", "How do the ideas in this section connect to the broader publication?"),
                                                    ],
                                                    auto_prompt: None,
                                                });
                                            },
                                            SparklesIcon { class: "w-4 h-4".to_string() }
                                            span { class: "hidden md:inline", "Ask AI" }
                                        }
                                    }
                                }
                                #[cfg(not(feature = "ai_chat"))]
                                {
                                    let _ = pub_tree;
                                    rsx! {}
                                }
                            }
                        }

                        // Export (.adoc / .md / Print)
                        if let Some(ref pub_tree) = tree_opt {
                            PublicationDownloadMenu {
                                tree: pub_tree.clone(),
                                on_tree_updated: move |updated| {
                                    tree.set(Some(updated));
                                },
                            }
                        }

                        // NKBIP-04 Bookshelf toggle
                        if let Some(ref pub_tree) = tree_opt {
                            if has_signer {
                                {
                                    let on_shelf = directory_store::is_publication_in_bookshelf(&pub_tree.root.a_tag);
                                    let root_for_shelf = pub_tree.root.clone();
                                    rsx! {
                                        button {
                                            r#type: "button",
                                            disabled: *shelf_busy.read(),
                                            title: if on_shelf { "Remove from Bookshelf (NKBIP-04)" } else { "Save to Bookshelf (NKBIP-04)" },
                                            class: if on_shelf {
                                                "p-2 rounded-full text-primary bg-primary/10 hover:bg-primary/15 transition cursor-pointer"
                                            } else {
                                                "p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer"
                                            },
                                            onclick: move |_| {
                                                if *shelf_busy.peek() {
                                                    return;
                                                }
                                                let p = root_for_shelf.clone();
                                                shelf_busy.set(true);
                                                spawn(async move {
                                                    match directory_store::toggle_publication_in_bookshelf(&p, false).await {
                                                        Ok(added) => toast.success(
                                                            if added { "Saved to Bookshelf".to_string() } else { "Removed from Bookshelf".to_string() },
                                                            ToastOptions::new().duration(Duration::from_secs(2)),
                                                        ),
                                                        Err(e) => toast.error(
                                                            format!("Bookshelf update failed: {e}"),
                                                            ToastOptions::new().duration(Duration::from_secs(4)),
                                                        ),
                                                    }
                                                    shelf_busy.set(false);
                                                });
                                            },
                                            BookmarkIcon { class: "w-4.5 h-4.5".to_string(), filled: on_shelf }
                                        }
                                        PinSaveButton {
                                            content_type: crate::stores::pin_boards_store::PinContentType::Publication,
                                            reference: crate::stores::pin_boards_store::PinReference::Coordinate {
                                                address: pub_tree.root.a_tag.clone(),
                                                relay_hint: None,
                                            },
                                            title: Some(pub_tree.root.title.clone()),
                                            image: pub_tree.root.cover_image.clone(),
                                            domain_preset: Some(crate::stores::pin_boards_store::BoardDomainId::Reading),
                                            label: Some("Save to Reading Board".to_string()),
                                            icon_only: true,
                                        }
                                    }
                                }
                            }

                            // Edit CTA for author
                            if current_user_pk.as_deref() == Some(pub_tree.root.event.pubkey.to_hex().as_str()) {
                                Link {
                                    to: crate::route_paths::publication_new(Some(&(pub_tree.root.naddr.clone()))),
                                    title: "Edit publication",
                                    class: "p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition",
                                    PenSquareIcon { class: "w-4 h-4".to_string() }
                                }
                            }

                            button {
                                r#type: "button",
                                title: "Publication metadata & external IDs",
                                class: "p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                onclick: move |_| show_info_sheet.set(true),
                                InfoIcon { class: "w-4.5 h-4.5".to_string() }
                            }
                            button {
                                r#type: "button",
                                title: "Share",
                                class: "p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                onclick: move |_| show_share_modal.set(true),
                                ShareIcon { class: "w-4.5 h-4.5".to_string() }
                            }
                        }
                    }
                }
            }

            if let Some(ref e) = *error.read() {
                div { class: "flex-1 flex items-center justify-center p-6",
                    div { class: "rounded-2xl bg-destructive/10 border border-destructive/25 p-6 max-w-md text-center space-y-3",
                        AlertTriangleIcon { class: "w-8 h-8 text-destructive mx-auto".to_string() }
                        p { class: "text-sm text-destructive", "Error loading publication: {e}" }
                        button {
                            r#type: "button",
                            class: "px-4 py-2 rounded-full bg-primary text-primary-foreground text-sm font-medium cursor-pointer",
                            onclick: go_back,
                            "Back to Publications"
                        }
                    }
                }
            } else if !client_init || (*loading.read() && tree_opt.is_none()) {
                div { class: "flex-1 flex max-w-7xl w-full mx-auto",
                    aside { class: "hidden lg:block w-64 shrink-0 border-r border-border/60",
                        PublicationTocSkeleton {}
                    }
                    main { class: "flex-1 p-6 max-w-3xl mx-auto",
                        PublicationSectionSkeleton {}
                    }
                }
            } else if let Some(ref pub_tree) = tree_opt {
                {
                    let root = &pub_tree.root;
                    let author_hex = root.event.pubkey.to_hex();
                    let author_profile = profiles::get_profile_tracked(&author_hex);
                    if author_profile.is_none() {
                        profiles::queue_profile_request(author_hex.clone());
                    }
                    let author_name = author_profile
                        .as_ref()
                        .and_then(profiles::display_name_or_name)
                        .or_else(|| root.author.clone())
                        .unwrap_or_else(|| format_npub_short(&author_hex));
                    let author_pic = author_profile.as_ref().and_then(|p| p.picture.clone());
                    let author_nip05 = author_profile.as_ref().and_then(|p| p.nip05.clone());
                    let author_lud16 = author_profile.as_ref().and_then(|p| p.lud16.clone());
                    let author_lud06 = author_profile.as_ref().and_then(|p| p.lud06.clone());
                    let is_own = current_user_pk.as_deref() == Some(author_hex.as_str());
                    let ordered_addrs = pub_tree.ordered_reading_addresses();
                    let sel_addr = selected_section.read().clone();
                    let is_sec_loading = sel_addr
                        .as_ref()
                        .is_some_and(|a| section_loading.read().contains(a));
                    let sec_err = sel_addr
                        .as_ref()
                        .and_then(|a| section_errors.read().get(a).cloned());

                    rsx! {
                        div { class: "flex-1 flex w-full max-w-[1440px] mx-auto items-start",
                            // Left sticky TOC sidebar (`.scrollbar-minimal`)
                            aside { class: "hidden lg:block w-64 shrink-0 border-r border-border/60 sticky top-[52px] h-[calc(100dvh-52px)] overflow-y-auto scrollbar-minimal",
                                PublicationTocDynamic {
                                    tree: pub_tree.clone(),
                                    selected: sel_addr.clone(),
                                    current_parent: current_toc_parent.read().clone(),
                                    on_select: on_section_select,
                                    on_back: on_toc_back,
                                    on_sections_resolved: Some(on_sections_resolved),
                                }
                            }

                            // Center Reading Column
                            main { class: "flex-1 min-w-0",
                                // Progress strip + mobile horizontal pills
                                div { class: "sticky top-[52px] z-10 bg-background/90 backdrop-blur-sm px-4 sm:px-6 py-2.5 border-b border-border/60",
                                    PublicationProgress {
                                        tree: pub_tree.clone(),
                                        current_section: sel_addr.clone(),
                                    }
                                    div { class: "lg:hidden mt-2",
                                        PublicationTocHorizontal {
                                            tree: pub_tree.clone(),
                                            selected: sel_addr.clone(),
                                            on_select: on_section_select,
                                        }
                                    }
                                }

                                div { class: "mx-auto px-4 sm:px-6 py-6 sm:py-8 {measure_cls}",
                                    NoteFollowReportBanner { event_id: root.event.id.to_hex() }

                                    // Compact Author & Book Provenance Header
                                    div { class: "mb-6 pb-4 border-b border-border/60 flex items-center justify-between gap-3 flex-wrap",
                                        div { class: "flex items-center gap-2.5 min-w-0 flex-wrap",
                                            Link {
                                                to: crate::route_paths::profile(&(crate::utils::nips::nip19_urls::profile_route_id(&author_hex))),
                                                class: "inline-flex items-center gap-2 hover:opacity-85 transition",
                                                UserAvatar {
                                                    picture: author_pic.clone(),
                                                    name: author_name.clone(),
                                                    class: "w-8 h-8 rounded-full".to_string(),
                                                    author_pubkey: Some(author_hex.clone()),
                                                }
                                                span { class: "text-sm font-semibold text-foreground truncate", "{author_name}" }
                                            }
                                            if let Some(ref nip05) = author_nip05 {
                                                Nip05Badge {
                                                    pubkey: author_hex.clone(),
                                                    nip05: nip05.clone(),
                                                    show_address: false,
                                                }
                                            }
                                            WotAuthorCue { author_pubkey: author_hex.clone() }
                                            ProfileTrustBadge {
                                                pubkey_hex: author_hex.clone(),
                                                is_own_profile: is_own,
                                                on_open_sheet: move |_| show_trust_sheet.set(true),
                                            }
                                        }
                                        div { class: "flex items-center gap-1.5 text-xs text-muted-foreground",
                                            if let Some(ref ver) = root.version {
                                                span { class: "px-2 py-0.5 rounded-full bg-muted font-mono", "v{ver}" }
                                            }
                                            span { "{format_relative_time_ex(root.event.created_at, true, true)}" }
                                            ContentMenu {
                                                content_type: ContentMenuType::Publication,
                                                author_pubkey: author_hex.clone(),
                                                naddr: root.naddr.clone(),
                                                event_id: Some(root.event.id.to_hex()),
                                                title: Some(root.title.clone()),
                                            }
                                        }
                                    }

                                    // Reading Flow: Continuous vertical stream vs. Chapter-by-Chapter default
                                    if reading_flow == PublicationReadingFlow::Continuous {
                                        div { class: "space-y-12",
                                            for (idx, addr) in ordered_addrs.iter().take(vis_count).enumerate() {
                                                if let Some(sec) = pub_tree.sections.get(addr) {
                                                    div {
                                                        key: "cont-{addr}",
                                                        class: "pb-10 border-b border-border/60 last:border-0",
                                                        div { class: "mb-3 flex items-center justify-between text-xs text-muted-foreground",
                                                            span { class: "font-mono uppercase tracking-wider", "Chapter {idx + 1}" }
                                                            SectionMetadata { section: sec.clone() }
                                                        }
                                                        PublicationSectionContent {
                                                            section: sec.clone(),
                                                            auto_update: root.auto_update,
                                                            prose_class: Some(prose_cls.clone()),
                                                            prose_style: Some(prose_style.clone()),
                                                            highlights: inline_highlight_spans.clone(),
                                                            on_child_select: Some(on_section_select),
                                                            on_children_loaded: Some(on_sections_resolved),
                                                        }
                                                    }
                                                } else if let Some(err_msg) = section_errors.read().get(addr).cloned() {
                                                    {
                                                        let retry_addr = addr.clone();
                                                        rsx! {
                                                            div {
                                                                key: "cont-err-{addr}",
                                                                class: "rounded-2xl bg-destructive/10 border border-destructive/25 p-5 text-center space-y-2.5",
                                                                div { class: "flex items-center justify-center gap-2 text-destructive font-semibold text-sm",
                                                                    AlertTriangleIcon { class: "w-4 h-4".to_string() }
                                                                    span { "Chapter {idx + 1} could not be loaded" }
                                                                }
                                                                p { class: "text-xs text-muted-foreground", "{err_msg}" }
                                                                button {
                                                                    r#type: "button",
                                                                    class: "inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-full bg-primary text-primary-foreground text-xs font-medium cursor-pointer",
                                                                    onclick: move |_| {
                                                                        section_errors.write().remove(&retry_addr);
                                                                        continuous_attempted.write().remove(&retry_addr);
                                                                        let next = continuous_retry_tick.peek().wrapping_add(1);
                                                                        continuous_retry_tick.set(next);
                                                                    },
                                                                    RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                                                                    "Retry"
                                                                }
                                                            }
                                                        }
                                                    }
                                                } else {
                                                    div { key: "cont-skel-{addr}",
                                                        PublicationSectionSkeleton {}
                                                    }
                                                }
                                            }
                                            if vis_count < ordered_addrs.len() {
                                                div { class: "text-center pt-2",
                                                    button {
                                                        r#type: "button",
                                                        class: "px-5 py-2.5 rounded-full bg-primary text-primary-foreground text-sm font-medium hover:bg-primary/90 transition cursor-pointer",
                                                        onclick: move |_| {
                                                            let next = *continuous_visible.peek() + CONTINUOUS_BATCH_SIZE;
                                                            continuous_visible.set(next);
                                                        },
                                                        "Load Next Chapters ({ordered_addrs.len().saturating_sub(vis_count)} remaining)"
                                                    }
                                                }
                                            }
                                        }
                                    } else if is_sec_loading {
                                        PublicationSectionSkeleton {}
                                    } else if let Some(err_msg) = sec_err {
                                        {
                                            let retry_addr = sel_addr.clone().unwrap_or_default();
                                            rsx! {
                                                div { class: "rounded-2xl bg-destructive/10 border border-destructive/25 p-6 text-center space-y-3 my-8",
                                                    div { class: "flex items-center justify-center gap-2 text-destructive font-semibold text-sm",
                                                        AlertTriangleIcon { class: "w-5 h-5".to_string() }
                                                        span { "Failed to load section" }
                                                    }
                                                    p { class: "text-xs text-muted-foreground", "{err_msg}" }
                                                    button {
                                                        r#type: "button",
                                                        class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-full bg-primary text-primary-foreground text-xs font-medium cursor-pointer",
                                                        onclick: move |_| {
                                                            section_errors.write().remove(&retry_addr);
                                                        },
                                                        RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                                                        "Retry"
                                                    }
                                                }
                                            }
                                        }
                                    } else if let Some(ref sec) = active_sec {
                                        {
                                            let sec_for_copy = sec.content.clone();
                                            let sec_for_latest = sec.a_tag.clone();
                                            let sec_relay_hint = pub_tree
                                                .find_section_ref(&sec.a_tag)
                                                .and_then(|r| r.relay_hint);
                                            let auto_upd_for_latest = root.auto_update;
                                            let (prev, next) = nav_sections.read().clone();
                                            rsx! {
                                                // `auto-update: ask` newer revision banner
                                                if sec.has_newer_version {
                                                    div { class: "mb-5 rounded-2xl bg-amber-500/10 border border-amber-500/25 px-4 py-3 flex items-center justify-between gap-3 flex-wrap text-xs",
                                                        span { class: "text-amber-800 dark:text-amber-200 font-medium",
                                                            "A newer revision of this section is available on relays."
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            class: "px-3 py-1 rounded-full bg-amber-600 text-white font-medium hover:bg-amber-700 transition cursor-pointer",
                                                            onclick: move |_| {
                                                                let addr_c = sec_for_latest.clone();
                                                                let hint_c = sec_relay_hint.clone();
                                                                spawn(async move {
                                                                    let sref = publication_store::SectionReference {
                                                                        address: addr_c,
                                                                        relay_hint: hint_c,
                                                                        event_id: None,
                                                                    };
                                                                    let parent_seen_on = tree
                                                                        .peek()
                                                                        .as_ref()
                                                                        .map(|t| t.parent_seen_on_for(&sref.address))
                                                                        .unwrap_or_default();
                                                                    let parent_author = tree
                                                                        .peek()
                                                                        .as_ref()
                                                                        .map(|t| t.root.event.pubkey.to_hex());
                                                                    if let Ok(Some(latest)) =
                                                                        publication_store::fetch_single_section_with_fallback(
                                                                            &sref,
                                                                            auto_upd_for_latest,
                                                                            true,
                                                                            &parent_seen_on,
                                                                            parent_author.as_deref(),
                                                                        )
                                                                        .await
                                                                    {
                                                                        let mut guard_tree = tree.write();
                                                                        if let Some(ref mut t) = *guard_tree {
                                                                            t.resolve_section(latest);
                                                                        }
                                                                    }
                                                                });
                                                            },
                                                            "Load Latest"
                                                        }
                                                    }
                                                }

                                                div { class: "mb-4 flex items-center justify-between gap-2 flex-wrap",
                                                    SectionMetadata { section: sec.clone() }
                                                    button {
                                                        r#type: "button",
                                                        class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium border border-border/70 hover:bg-accent transition cursor-pointer",
                                                        onclick: move |_| {
                                                            let c = sec_for_copy.clone();
                                                            spawn(async move {
                                                                if copy_formatted_content(&c).await.is_ok() {
                                                                    copied.set(true);
                                                                    crate::platform::timer::sleep_ms(1800).await;
                                                                    copied.set(false);
                                                                }
                                                            });
                                                        },
                                                        if *copied.read() {
                                                            CheckIcon { class: "w-3.5 h-3.5 text-emerald-500".to_string() }
                                                            span { "Copied" }
                                                        } else {
                                                            CopyIcon { class: "w-3.5 h-3.5".to_string() }
                                                            span { "Copy Section" }
                                                        }
                                                    }
                                                }

                                                PublicationSectionContent {
                                                    section: sec.clone(),
                                                    auto_update: root.auto_update,
                                                    prose_class: Some(prose_cls.clone()),
                                                    prose_style: Some(prose_style.clone()),
                                                    highlights: inline_highlight_spans.clone(),
                                                    on_citations_loaded: Some(on_citations_loaded),
                                                    on_headings_ready: Some(on_headings_ready),
                                                    on_child_select: Some(on_section_select),
                                                    on_children_loaded: Some(on_sections_resolved),
                                                }

                                                SectionNavigation {
                                                    prev_section: prev,
                                                    next_section: next,
                                                    on_navigate: on_section_select,
                                                }
                                            }
                                        }
                                    } else {
                                        // Cover / Empty Book Summary
                                        div { class: "text-center py-14 space-y-4",
                                            h2 { class: "nb-font-editorial text-3xl font-bold text-foreground",
                                                "{root.title}"
                                            }
                                            if let Some(ref author) = root.author {
                                                p { class: "text-base text-muted-foreground", "by {author}" }
                                            }
                                            if let Some(ref summary) = root.summary {
                                                p { class: "text-sm text-muted-foreground max-w-lg mx-auto leading-relaxed",
                                                    "{summary}"
                                                }
                                            }
                                            p { class: "text-xs text-muted-foreground",
                                                "{root.section_addresses.len()} section(s)"
                                            }
                                        }
                                    }

                                    // NKBIP-02 Related via Embeddings (auto-hidden when 0 embeddings exist!)
                                    RelatedEmbeddingsPanel {
                                        source_event_id: active_sec
                                            .as_ref()
                                            .map(|s| s.event.id.to_hex())
                                            .unwrap_or_else(|| root.event.id.to_hex()),
                                    }

                                    // Distraction-free Discussion, Reactions, Zaps & Highlights (toggled from header)
                                    if *show_social_panel.read() {
                                        div { class: "mt-8 pt-6 border-t border-border/70 space-y-6",
                                            div { class: "flex items-center flex-wrap gap-2",
                                                EventReactionButton {
                                                    event_id: root.event.id.to_hex(),
                                                    author_pubkey: root.event.pubkey.to_hex(),
                                                    has_signer,
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium bg-muted/60 hover:bg-accent transition cursor-pointer",
                                                    onclick: move |_| show_zap_modal.set(true),
                                                    ZapIcon { class: "w-4 h-4 text-amber-500".to_string() }
                                                    "Zap Author"
                                                }
                                                if has_signer {
                                                    button {
                                                        r#type: "button",
                                                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium bg-primary text-primary-foreground hover:bg-primary/90 transition ml-auto cursor-pointer",
                                                        onclick: move |_| {
                                                            let cur = *show_comment_composer.peek();
                                                            show_comment_composer.set(!cur);
                                                        },
                                                        "Add Comment"
                                                    }
                                                }
                                            }

                                            if !highlights.read().is_empty() {
                                                div { class: "space-y-2",
                                                    h3 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                                                        "Community Highlights ({highlights.read().len()})"
                                                    }
                                                    div { class: "space-y-2",
                                                        for hl in highlights.read().iter().take(8) {
                                                            blockquote {
                                                                key: "{hl.event.id.to_hex()}",
                                                                class: "border-l-2 border-amber-500/60 bg-amber-500/6 rounded-r-xl px-3.5 py-2 text-xs sm:text-sm text-foreground/90",
                                                                "“{hl.content}”"
                                                            }
                                                        }
                                                    }
                                                }
                                            }

                                            if *show_comment_composer.read() && has_signer {
                                                ReplyComposer {
                                                    target: root.event.clone(),
                                                    root_event: None,
                                                    on_close: move |_| show_comment_composer.set(false),
                                                    on_success: move |new_ev: NostrEvent| {
                                                        pending_comment_reply.set(Some(new_ev));
                                                        show_comment_composer.set(false);
                                                    },
                                                }
                                            }

                                            CoordinateCommentsSection {
                                                root: root.event.clone(),
                                                coordinate: Some(
                                                    Coordinate::new(
                                                        root.event.kind,
                                                        root.event.pubkey,
                                                    )
                                                    .identifier(&root.d_tag),
                                                ),
                                                pending_reply: Some(pending_comment_reply),
                                                on_count_change: move |c: usize| {
                                                    comment_count_sig.set(c);
                                                },
                                                cached_muted_posts: cached_muted_posts.read().clone(),
                                                cached_blocked_users: cached_blocked_users.read().clone(),
                                                cached_muted_words: cached_muted_words.read().clone(),
                                                trailing: None,
                                            }
                                        }
                                    }
                                }
                            }

                            // Right sticky outline & Referenced Books (`.scrollbar-minimal`)
                            if let Some(ref sec) = active_sec {
                                {
                                    let book_refs = extract_book_wikilinks(&sec.content);
                                    let has_headings = !headings.read().is_empty();
                                    if has_headings || !book_refs.is_empty() {
                                        rsx! {
                                            aside { class: "hidden xl:block w-56 shrink-0 border-l border-border/60 sticky top-[52px] h-[calc(100dvh-52px)] overflow-y-auto scrollbar-minimal p-4 space-y-6",
                                                SectionOutline {
                                                    headings: headings.read().clone(),
                                                }
                                                if !book_refs.is_empty() {
                                                    div { class: "pt-4 border-t border-border/60",
                                                        h3 { class: "text-[11px] font-semibold text-muted-foreground uppercase tracking-[0.14em] mb-2.5 flex items-center gap-1.5",
                                                            BookOpenIcon { class: "w-3.5 h-3.5".to_string() }
                                                            "Referenced Books"
                                                        }
                                                        ul { class: "space-y-2",
                                                            for book_ref in book_refs.iter() {
                                                                li { key: "{book_ref.raw}",
                                                                    Link {
                                                                        class: "text-xs text-muted-foreground hover:text-primary transition flex items-start gap-1.5",
                                                                        to: crate::route_paths::publication_search(&(book_ref.to_query_string())),
                                                                        Link2Icon { class: "w-3 h-3 mt-0.5 shrink-0".to_string() }
                                                                        span { "{book_ref.display_text()}" }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    } else {
                                        rsx! {}
                                    }
                                }
                            }
                        }

                        // Mobile TOC Sheet Drawer
                        if *show_mobile_toc.read() {
                            Sheet {
                                open: true,
                                on_open_change: move |open: bool| show_mobile_toc.set(open),
                                SheetContent {
                                    side: SheetSide::Left,
                                    class: Some("w-80 max-w-[85vw] bg-background border-r border-border p-0 flex flex-col".to_string()),
                                    SheetHeader {
                                        class: Some("px-4 py-3 border-b border-border/70".to_string()),
                                        SheetTitle { "Table of Contents" }
                                    }
                                    div { class: "flex-1 overflow-y-auto scrollbar-styled",
                                        PublicationTocDynamic {
                                            tree: pub_tree.clone(),
                                            selected: sel_addr.clone(),
                                            current_parent: current_toc_parent.read().clone(),
                                            on_select: on_section_select,
                                            on_back: on_toc_back,
                                            on_sections_resolved: Some(on_sections_resolved),
                                        }
                                    }
                                }
                            }
                        }

                        // NKBIP-01 Metadata, External IDs & Derivative Attribution Sheet
                        if *show_info_sheet.read() {
                            Sheet {
                                open: true,
                                on_open_change: move |open: bool| show_info_sheet.set(open),
                                SheetContent {
                                    side: SheetSide::Right,
                                    class: Some("w-full max-w-md bg-background border-l border-border p-0 flex flex-col".to_string()),
                                    SheetHeader {
                                        class: Some("px-5 py-4 border-b border-border/70".to_string()),
                                        SheetTitle { "Publication Details" }
                                    }
                                    div { class: "flex-1 overflow-y-auto scrollbar-styled p-5 space-y-4 text-sm",
                                        div { class: "space-y-1",
                                            p { class: "text-[11px] uppercase tracking-wider font-semibold text-muted-foreground", "Title" }
                                            p { class: "font-semibold text-foreground", "{root.title}" }
                                        }
                                        if !root.authors.is_empty() {
                                            div { class: "space-y-1",
                                                p { class: "text-[11px] uppercase tracking-wider font-semibold text-muted-foreground", "Contributors" }
                                                ul { class: "space-y-1",
                                                    for (idx, (name, role)) in root.authors.iter().enumerate() {
                                                        li { key: "auth-{idx}", class: "flex items-center gap-2",
                                                            span { class: "font-medium text-foreground", "{name}" }
                                                            if let Some(r) = role {
                                                                span { class: "px-2 py-0.5 rounded-full text-[11px] bg-muted text-muted-foreground capitalize", "{r}" }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                        if let Some(ref sum) = root.summary {
                                            div { class: "space-y-1",
                                                p { class: "text-[11px] uppercase tracking-wider font-semibold text-muted-foreground", "Summary" }
                                                p { class: "text-muted-foreground leading-relaxed", "{sum}" }
                                            }
                                        }
                                        div { class: "grid grid-cols-2 gap-3 pt-2 border-t border-border/60 text-xs",
                                            div {
                                                span { class: "text-muted-foreground block", "Type" }
                                                span { class: "font-medium capitalize", "{root.pub_type.as_str()}" }
                                            }
                                            div {
                                                span { class: "text-muted-foreground block", "Auto-Update" }
                                                span { class: "font-mono", "{root.auto_update.as_str()}" }
                                            }
                                            if let Some(ref ver) = root.version {
                                                div {
                                                    span { class: "text-muted-foreground block", "Version" }
                                                    span { class: "font-mono", "{ver}" }
                                                }
                                            }
                                            if let Some(ref pub_on) = root.published_on_str {
                                                div {
                                                    span { class: "text-muted-foreground block", "Published On" }
                                                    span { class: "font-mono", "{pub_on}" }
                                                }
                                            }
                                            if let Some(ref pub_by) = root.published_by {
                                                div { class: "col-span-2",
                                                    span { class: "text-muted-foreground block", "Publisher" }
                                                    span { class: "font-medium", "{pub_by}" }
                                                }
                                            }
                                        }
                                        if !root.external_ids.is_empty() {
                                            div { class: "space-y-1.5 pt-2 border-t border-border/60",
                                                p { class: "text-[11px] uppercase tracking-wider font-semibold text-muted-foreground", "External Identifiers (i-tags)" }
                                                div { class: "flex flex-wrap gap-1.5",
                                                    for ext in root.external_ids.iter() {
                                                        span { key: "{ext}", class: "px-2.5 py-1 rounded-lg bg-muted font-mono text-xs break-all", "{ext}" }
                                                    }
                                                }
                                            }
                                        }
                                        if let Some(ref src) = root.source_url {
                                            div { class: "space-y-1 pt-2 border-t border-border/60",
                                                p { class: "text-[11px] uppercase tracking-wider font-semibold text-muted-foreground", "Source" }
                                                if is_valid_http_url(src) {
                                                    a {
                                                        href: "{src}",
                                                        target: "_blank",
                                                        rel: "noopener noreferrer",
                                                        class: "inline-flex items-center gap-1 text-xs text-primary hover:underline break-all",
                                                        span { "{src}" }
                                                        ExternalLinkIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                                    }
                                                } else {
                                                    span { class: "text-xs text-muted-foreground break-all", "{src}" }
                                                }
                                            }
                                        }
                                        if root.original_author.is_some() || root.original_event.is_some() {
                                            div { class: "space-y-1 pt-2 border-t border-border/60 text-xs",
                                                p { class: "text-[11px] uppercase tracking-wider font-semibold text-muted-foreground", "Derivative Attribution" }
                                                if let Some(ref oa) = root.original_author {
                                                    p { class: "font-mono text-muted-foreground break-all", "Author: {oa}" }
                                                }
                                                if let Some(ref oe) = root.original_event {
                                                    p { class: "font-mono text-muted-foreground break-all", "Source: {oe}" }
                                                }
                                            }
                                        }
                                        if !root.seen_on.is_empty() {
                                            div { class: "space-y-1.5 pt-2 border-t border-border/60",
                                                p { class: "text-[11px] uppercase tracking-wider font-semibold text-muted-foreground", "Seen on Relays" }
                                                div { class: "flex flex-wrap gap-1.5",
                                                    for r in root.seen_on.iter().take(6) {
                                                        span { key: "{r}", class: "px-2 py-0.5 rounded-full bg-muted text-[11px] font-mono text-muted-foreground", "{r}" }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        if *show_zap_modal.read() {
                            ZapModal {
                                recipient_pubkey: author_hex.clone(),
                                recipient_name: author_name.clone(),
                                lud16: author_lud16,
                                lud06: author_lud06,
                                event_id: Some(root.event.id.to_hex()),
                                on_close: move |_| show_zap_modal.set(false),
                            }
                        }

                        ProfileTrustSheet {
                            open: show_trust_sheet,
                            pubkey_hex: author_hex,
                            display_name: author_name,
                            ore_stats: trust_ore_stats,
                        }
                    }
                }
            } else {
                div { class: "flex-1 flex items-center justify-center p-6",
                    div { class: "text-center space-y-3",
                        BookOpenIcon { class: "w-14 h-14 text-muted-foreground/60 mx-auto".to_string() }
                        h2 { class: "text-xl font-semibold text-foreground", "Publication Not Found" }
                        p { class: "text-sm text-muted-foreground", "This publication doesn't exist or couldn't be loaded." }
                        button {
                            r#type: "button",
                            class: "px-4 py-2 rounded-full bg-primary text-primary-foreground text-sm font-medium cursor-pointer",
                            onclick: go_back,
                            "Back to Publications"
                        }
                    }
                }
            }

            if *show_display_modal.read() {
                ArticleDisplayModal {
                    show_reading_flow: true,
                    on_close: move |_| show_display_modal.set(false),
                }
            }

            if *show_share_modal.read()
                && let Some(ref pub_tree) = tree_opt
            {
                ShareModal {
                    target: ShareTarget::event(&pub_tree.root.event, None),
                    on_close: move |_| show_share_modal.set(false),
                }
            }
        }
    }
}
