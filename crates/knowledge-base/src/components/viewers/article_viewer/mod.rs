//! Editorial Long-Form Article Reader (`ArticleViewer`).
//!
//! Renders NIP-23 long-form articles (Kind 30023) with reading progress tracking,
//! sticky Table of Contents + scroll-spy, Focus Mode, NIP-78 synced typography
//! (`Aa`), selection-to-highlight public NIP-84 highlights, verified addressable
//! zaps/reactions/bookmarks, "More from Author" footer, and NIP-22 comments.

mod author_footer;
pub use nostrblue_shared_ui::components::reader_kit::display_modal;
mod engagement_bar;
mod header;
pub mod highlights_panel;
pub use nostrblue_shared_ui::components::reader_kit::selection_toolbar;
pub use nostrblue_shared_ui::components::reader_kit::toc_rail;

use crate::components::icons::{BookOpenIcon, MessageCircleIcon};
use crate::components::markdown_enhancements::pulse_highlight_element;
use crate::components::viewers::viewer_shell::{ViewerError, ViewerLoading, ViewerNotFound};
use crate::components::{
    ArticleContent, ClientInitializing, CoordinateCommentsSection, PanelErrorBoundary,
    ProfileTrustSheet, ReplyComposer, ShareModal, ShareTarget, Sheet, SheetContent,
    SheetDescription, SheetSide, SheetTitle, ZapModal,
};
use crate::hooks::{
    use_author_metadata, use_mute_block_cache, use_stale_guard, use_viewer_event, ViewerEventRef,
};
use crate::services::brainstorm::PubkeyStatsResponse;
use crate::stores::article_progress::{
    get_progress, save_progress, ArticleReadingProgress,
};
use crate::stores::settings_store::{AppSettingsStoreExt, SETTINGS};
use crate::stores::social::wot_store;
use crate::stores::{auth_store, nostr_client};
use crate::utils::article_meta::{
    calculate_read_time, get_coordinate, get_hashtags, get_identifier, get_image, get_title,
};
use crate::utils::markdown::{ArticleHeading, ArticleHighlightSpan};
use crate::utils::nip84::{self, Highlight, HighlightColor};
use crate::utils::{nip36, truncate_pubkey};
use author_footer::ArticleAuthorFooter;
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use display_modal::{
    article_measure_class, article_prose_classes, article_prose_style, article_surface_class,
    ArticleDisplayModal,
};
use engagement_bar::{fetch_verified_article_zaps, ArticleEngagementBar, ArticleZapSummary};
use header::{ArticleEditorialHero, ArticleReaderTopBar};
use highlights_panel::{inline_visible_highlights, ArticleHighlightsPanel, HighlightsFilter};
use nostr_sdk::prelude::{Event as NostrEvent, Tag};
use selection_toolbar::{
    clear_browser_selection, selection_listener_script, ArticleHighlightModal,
    ArticleSelectionToolbar, TextSelectionPayload,
};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use toc_rail::{
    scroll_to_article_pct_script, scroll_tracker_script, ArticleScrollTelemetry, ArticleTocList,
};

static ARTICLE_VIEWER_SEQ: AtomicU64 = AtomicU64::new(1);

#[component]
pub fn ArticleViewer(naddr: String) -> Element {
    let nav = use_navigator();
    let toast = consume_toast();
    let article_res = use_viewer_event(Some(ViewerEventRef::Naddr(naddr.clone())), None);
    let article = article_res.event;
    let author_pubkey_hex = article
        .read()
        .as_ref()
        .map(|e| e.pubkey.to_hex())
        .unwrap_or_default();
    let author_metadata = use_author_metadata(author_pubkey_hex.clone());
    let mut comment_count_sig = use_signal(|| 0usize);
    let mut pending_comment_reply = use_signal(|| None::<NostrEvent>);
    let (cached_muted_posts, cached_blocked_users, cached_muted_words) = use_mute_block_cache();

    let reader_prefs = SETTINGS.resolve().articles().cloned();

    // Unique DOM anchors for scroll tracking & text selection.
    let seq = use_hook(|| ARTICLE_VIEWER_SEQ.fetch_add(1, Ordering::Relaxed));
    let article_dom_id = format!("nb-article-shell-{seq}");
    let prose_dom_id = format!("nb-article-prose-{seq}");

    // UI overlays & reader controls.
    let mut show_comment_composer = use_signal(|| false);
    let mut show_share_modal = use_signal(|| false);
    let mut show_zap_modal = use_signal(|| false);
    let mut show_display_modal = use_signal(|| false);
    let mut show_highlight_modal = use_signal(|| false);
    let mut show_trust_sheet = use_signal(|| false);
    let mut ore_stats = use_signal(|| None::<PubkeyStatsResponse>);
    let trust_guard = use_stale_guard();
    let mut show_toc_panel = use_signal(|| true);
    let mut show_highlights_panel = use_signal(|| true);
    let mut mobile_toc_open = use_signal(|| false);
    let mut mobile_highlights_open = use_signal(|| false);
    let mut focus_mode = use_signal(|| false);

    // Extracted headings + scroll telemetry.
    let mut headings = use_signal(Vec::<ArticleHeading>::new);
    let mut scroll_pct = use_signal(|| 0u8);
    let mut active_heading = use_signal(|| None::<String>);
    let mut compact_header = use_signal(|| false);
    let mut resume_banner_pct = use_signal(|| None::<u8>);
    let mut last_saved_progress_at = use_signal(|| 0u64);

    // NIP-84 highlights on this article + active selection & WoT filter state.
    let mut article_highlights = use_signal(Vec::<Highlight>::new);
    let highlights_filter = use_signal(|| HighlightsFilter::All);
    let mut highlights_loading = use_signal(|| false);
    let mut active_highlight_id = use_signal(|| None::<String>);
    let mut active_selection = use_signal(|| None::<TextSelectionPayload>);
    let mut quick_highlight_saving = use_signal(|| false);
    let highlights_guard = use_stale_guard();

    // Verified NIP-57 zaps summary for this article.
    let mut zap_summary = use_signal(ArticleZapSummary::default);
    let zaps_guard = use_stale_guard();

    #[cfg(feature = "ai_chat")]
    let ask_ai_ctx = use_hook(|| {
        std::rc::Rc::new(std::cell::RefCell::new(
            None::<(String, Option<String>, String, String, usize)>,
        ))
    });
    #[cfg(feature = "ai_chat")]
    let on_ask_ai_cb = {
        let ctx = ask_ai_ctx.clone();
        use_callback(move |_: ()| {
            let Some((title_ai, summary_ai, naddr_ai, author_pk_ai, read_mins)) =
                ctx.borrow().clone()
            else {
                return;
            };
            let Some(sel) = active_selection.peek().clone() else {
                return;
            };
            let author_label = author_metadata
                .peek()
                .as_ref()
                .and_then(|m| {
                    m.display_name
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .or_else(|| m.name.as_deref().filter(|s| !s.trim().is_empty()))
                })
                .map(String::from)
                .unwrap_or_else(|| crate::utils::format::format_npub_short(&author_pk_ai));
            let trimmed_sel = sel.text.trim();
            let excerpt = if trimmed_sel.chars().count() > 280 {
                format!("{}…", trimmed_sel.chars().take(280).collect::<String>())
            } else {
                trimmed_sel.to_string()
            };
            let mut system_context = format!(
                "Long-form Nostr Article (NIP-23)\nTitle: {title_ai}\nAuthor: {author_label}\nAddress: nostr:{naddr_ai}\n"
            );
            if let Some(sum) = summary_ai.as_deref().filter(|s| !s.trim().is_empty()) {
                system_context.push_str(&format!("Article summary: {sum}\n"));
            }
            system_context.push_str(&format!("\nHighlighted passage:\n> {trimmed_sel}"));

            nostrblue_core::lifecycle::open_quick_ai_payload(
                nostrblue_core::lifecycle::QuickAiPayload {
                    kind: nostrblue_core::lifecycle::AiContextKind::Article,
                    title: title_ai.clone(),
                    subtitle: Some(format!("{author_label} · {read_mins} min read")),
                    excerpt,
                    system_context,
                    source_path: Some(crate::route_paths::article_detail(&naddr_ai)),
                    suggested_prompts: vec![
                        nostrblue_core::lifecycle::AiQuickPrompt::new(
                            "Explain passage",
                            "Explain this highlighted passage clearly in plain language.",
                        ),
                        nostrblue_core::lifecycle::AiQuickPrompt::new(
                            "Key takeaways",
                            "Summarize the key takeaways and implications of this passage.",
                        ),
                        nostrblue_core::lifecycle::AiQuickPrompt::new(
                            "Counterarguments",
                            "What assumptions, strengths, or counterarguments stand out in this excerpt?",
                        ),
                        nostrblue_core::lifecycle::AiQuickPrompt::new(
                            "Summarize article",
                            "Give a concise overview connecting this passage to the article's core thesis.",
                        ),
                    ],
                    auto_prompt: None,
                },
            );
            clear_browser_selection();
            active_selection.set(None);
        })
    };

    // Load resume checkpoint and on-demand NIP-85 trust assertion when article resolves.
    use_effect(move || {
        let Some(ev) = article.read().clone() else {
            resume_banner_pct.set(None);
            ore_stats.set(None);
            return;
        };
        if let Some(coord) = get_coordinate(&ev)
            && let Some(prev) = get_progress(&coord)
            && (8..90).contains(&prev.scroll_pct)
        {
            resume_banner_pct.set(Some(prev.scroll_pct));
        } else {
            resume_banner_pct.set(None);
        }

        let pk_hex = ev.pubkey.to_hex();
        let is_self = auth_store::get_pubkey()
            .as_deref()
            .is_some_and(|me| me.eq_ignore_ascii_case(&pk_hex));
        ore_stats.set(None);
        if !is_self && wot_store::is_wot_active() {
            let stamp = trust_guard.bump();
            spawn(async move {
                let nip85_summary =
                    wot_store::fetch_user_assertion_for_pubkey(pk_hex.clone()).await;
                if trust_guard.is_stale(stamp) {
                    return;
                }
                if nip85_summary.is_none()
                    && crate::services::search::brainstorm_observer::is_brainstorm_wot_enabled()
                {
                    let mode =
                        crate::services::search::brainstorm_observer::resolve_effective_observer(
                            false,
                        )
                        .await;
                    if let Ok(outcome) =
                        crate::services::brainstorm::pubkey_stats(&pk_hex, mode.ore_pov(), false)
                            .await
                        && !trust_guard.is_stale(stamp)
                    {
                        ore_stats.set(Some(outcome.data));
                    }
                }
            });
        }
    });

    // Fetch public NIP-84 highlights & verified zaps whenever the resolved article changes.
    use_effect(move || {
        let Some(ev) = article.read().clone() else {
            article_highlights.set(Vec::new());
            zap_summary.set(ArticleZapSummary::default());
            return;
        };
        let coord = get_coordinate(&ev);
        let eid_hex = ev.id.to_hex();

        if let Some(c) = coord {
            let hl_stamp = highlights_guard.bump();
            highlights_loading.set(true);
            spawn(async move {
                match nip84::fetch_highlights_for_article(&c, Some(&eid_hex), 100).await {
                    Ok(list) if !highlights_guard.is_stale(hl_stamp) => {
                        article_highlights.set(list);
                    }
                    Err(e) => log::debug!("Article highlights fetch skipped/failed: {e}"),
                    _ => {}
                }
                if !highlights_guard.is_stale(hl_stamp) {
                    highlights_loading.set(false);
                }
            });
        }

        let zap_stamp = zaps_guard.bump();
        let ev_for_zaps = ev.clone();
        spawn(async move {
            let summary = fetch_verified_article_zaps(&ev_for_zaps).await;
            if !zaps_guard.is_stale(zap_stamp) {
                zap_summary.set(summary);
            }
        });
    });

    // Scroll progress + TOC scroll-spy listener (single active task; cancelled on update/unmount).
    let scroll_guard = use_stale_guard();
    let scroll_task = use_hook(|| std::rc::Rc::new(std::cell::RefCell::new(None::<dioxus::core::Task>)));
    let last_scroll_key =
        use_hook(|| std::rc::Rc::new(std::cell::RefCell::new(None::<(String, Vec<String>)>)));
    let scroll_task_eff = scroll_task.clone();
    let last_scroll_key_eff = last_scroll_key.clone();
    let article_dom_id_scroll = article_dom_id.clone();
    let naddr_for_progress = naddr.clone();
    use_effect(move || {
        let Some(ev) = article.read().clone() else {
            if let Some(prev) = scroll_task_eff.borrow_mut().take() {
                prev.cancel();
            }
            let _ = scroll_guard.bump();
            *last_scroll_key_eff.borrow_mut() = None;
            let _ = document::eval(
                "if (window.__nbArticleScrollCleanup) { try { window.__nbArticleScrollCleanup(); } catch(_){} }",
            );
            return;
        };
        let heading_ids: Vec<String> = headings.read().iter().map(|h| h.id.clone()).collect();
        let next_key = (ev.id.to_hex(), heading_ids.clone());
        if *last_scroll_key_eff.borrow() == Some(next_key.clone())
            && scroll_task_eff.borrow().is_some()
        {
            return;
        }
        if let Some(prev) = scroll_task_eff.borrow_mut().take() {
            prev.cancel();
        }
        let token = scroll_guard.bump();
        *last_scroll_key_eff.borrow_mut() = Some(next_key);
        let el_id = article_dom_id_scroll.clone();
        let coord_opt = get_coordinate(&ev);
        let title_str = get_title(&ev);
        let author_pk = ev.pubkey.to_hex();
        let img_opt = get_image(&ev);
        let read_mins = calculate_read_time(&ev.content);
        let naddr_val = naddr_for_progress.clone();
        let task = spawn(async move {
            crate::platform::timer::sleep_ms(100).await;
            if scroll_guard.is_stale(token) {
                return;
            }
            let mut eval = document::eval(&scroll_tracker_script(&el_id, &heading_ids));
            while let Ok(t) = eval.recv::<ArticleScrollTelemetry>().await {
                if scroll_guard.is_stale(token) {
                    break;
                }
                scroll_pct.set(t.scroll_pct);
                active_heading.set(t.active_heading);
                compact_header.set(t.compact_header);
                if t.scroll_pct >= 5 {
                    resume_banner_pct.set(None);
                }
                let now = crate::platform::timestamp::now_secs();
                let prev_save = *last_saved_progress_at.peek();
                if t.scroll_pct >= 4 && now.saturating_sub(prev_save) >= 3 {
                    last_saved_progress_at.set(now);
                    if let Some(ref coord) = coord_opt {
                        save_progress(ArticleReadingProgress {
                            coordinate: coord.clone(),
                            naddr: naddr_val.clone(),
                            title: title_str.clone(),
                            author_pubkey: author_pk.clone(),
                            image: img_opt.clone(),
                            read_time_mins: read_mins,
                            scroll_pct: t.scroll_pct,
                            updated_at: now,
                        });
                    }
                }
            }
        });
        *scroll_task_eff.borrow_mut() = Some(task);
    });

    // Text-selection listener for selection-to-highlight floating toolbar (single active task).
    let selection_guard = use_stale_guard();
    let selection_task =
        use_hook(|| std::rc::Rc::new(std::cell::RefCell::new(None::<dioxus::core::Task>)));
    let last_selection_ev =
        use_hook(|| std::rc::Rc::new(std::cell::RefCell::new(None::<String>)));
    let selection_task_eff = selection_task.clone();
    let last_selection_ev_eff = last_selection_ev.clone();
    let prose_dom_id_sel = prose_dom_id.clone();
    use_effect(move || {
        let Some(ev_id_hex) = article.read().as_ref().map(|e| e.id.to_hex()) else {
            if let Some(prev) = selection_task_eff.borrow_mut().take() {
                prev.cancel();
            }
            let _ = selection_guard.bump();
            *last_selection_ev_eff.borrow_mut() = None;
            active_selection.set(None);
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
        let cid = prose_dom_id_sel.clone();
        let task = spawn(async move {
            crate::platform::timer::sleep_ms(120).await;
            if selection_guard.is_stale(token) {
                return;
            }
            let mut eval = document::eval(&selection_listener_script(&cid));
            while let Ok(payload) = eval.recv::<TextSelectionPayload>().await {
                if selection_guard.is_stale(token) {
                    break;
                }
                if payload.text.trim().is_empty() {
                    if !*show_highlight_modal.peek() {
                        active_selection.set(None);
                    }
                } else {
                    active_selection.set(Some(payload));
                }
            }
        });
        *selection_task_eff.borrow_mut() = Some(task);
    });

    // Clean up listener tasks and window scroll/selection listeners on unmount.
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

    let event_opt = article.read().clone();
    let loading = *article_res.loading.read();
    let error = article_res.error.read().clone();

    let header_title = event_opt.as_ref().map(get_title).unwrap_or_default();
    let header_read_mins = event_opt
        .as_ref()
        .map(|e| calculate_read_time(&e.content))
        .unwrap_or(1);
    let is_author = event_opt.as_ref().is_some_and(|e| {
        auth_store::get_pubkey()
            .as_deref()
            .is_some_and(|pk| pk.eq_ignore_ascii_case(&e.pubkey.to_hex()))
    });

    let headings_list = headings.read().clone();
    let highlights_list = article_highlights.read().clone();
    let is_focus = *focus_mode.read();
    let surface_cls = article_surface_class(&reader_prefs);
    let measure_cls = article_measure_class(&reader_prefs);
    let prose_cls = article_prose_classes(&reader_prefs);
    let prose_style = article_prose_style(&reader_prefs);

    let _wot_ver = *wot_store::WOT_VERSION.read();
    let wot_active = wot_store::is_wot_active();
    let my_pubkey_hl = auth_store::get_pubkey();
    let active_hl_filter = *highlights_filter.read();
    let inline_highlight_spans: Vec<ArticleHighlightSpan> = if reader_prefs.show_inline_highlights {
        inline_visible_highlights(
            &highlights_list,
            active_hl_filter,
            my_pubkey_hl.as_deref(),
            wot_active,
        )
        .into_iter()
        .map(|h| ArticleHighlightSpan {
            id: h.event.id.to_hex(),
            quote: h.content,
            color_id: h.color.unwrap_or(HighlightColor::Gold).id().to_string(),
        })
        .collect()
    } else {
        Vec::new()
    };

    let on_headings_ready = use_callback(move |next: Vec<ArticleHeading>| {
        if *headings.peek() != next {
            headings.set(next);
        }
    });

    let prose_dom_id_jump = prose_dom_id.clone();
    let on_jump_to_highlight = use_callback(move |hl_id: String| {
        active_highlight_id.set(Some(hl_id.clone()));
        mobile_highlights_open.set(false);
        pulse_highlight_element(&prose_dom_id_jump, &hl_id);
    });

    let on_inline_hl_click = use_callback(move |hl_id: String| {
        active_highlight_id.set(Some(hl_id));
        show_highlights_panel.set(true);
    });

    let show_left_rail = !is_focus && *show_toc_panel.read() && !headings_list.is_empty();
    let show_right_rail = !is_focus && *show_highlights_panel.read();

    rsx! {
        div { class: "min-h-dynamic-screen {surface_cls} transition-colors",
            ArticleReaderTopBar {
                title: header_title.clone(),
                compact_title_visible: *compact_header.read(),
                scroll_pct: *scroll_pct.read(),
                read_time_mins: header_read_mins,
                has_headings: !headings_list.is_empty(),
                highlights_count: highlights_list.len(),
                focus_mode: is_focus,
                show_toc_rail: show_left_rail,
                show_highlights_rail: show_right_rail,
                is_author,
                naddr: naddr.clone(),
                event: event_opt.clone(),
                on_toggle_toc: move |_| {
                    let cur = *show_toc_panel.peek();
                    show_toc_panel.set(!cur);
                    let m_cur = *mobile_toc_open.peek();
                    mobile_toc_open.set(!m_cur);
                },
                on_toggle_highlights: move |_| {
                    let cur = *show_highlights_panel.peek();
                    show_highlights_panel.set(!cur);
                    let m_cur = *mobile_highlights_open.peek();
                    mobile_highlights_open.set(!m_cur);
                },
                on_open_display: move |_| show_display_modal.set(true),
                on_toggle_focus: move |_| {
                    let cur = *focus_mode.peek();
                    focus_mode.set(!cur);
                },
            }

            if !*nostr_client::CLIENT_INITIALIZED.read() {
                ClientInitializing {}
            } else if loading {
                ViewerLoading { what: "article".to_string() }
            } else if let Some(ref err_msg) = error {
                ViewerError {
                    message: err_msg.clone(),
                    back_to: Some(crate::route_paths::articles().into()),
                    back_label: "Back to Articles".to_string(),
                    on_retry: Some(article_res.refresh),
                }
            } else if let Some(event) = event_opt {
                {
                    let title = get_title(&event);
                    let author_pk = event.pubkey.to_hex();
                    let event_id_hex = event.id.to_hex();
                    let coord_str = get_coordinate(&event).unwrap_or_default();
                    let identifier = get_identifier(&event);
                    let hashtags = get_hashtags(&event);
                    let content_warning = nip36::get_content_warning(&event.tags);
                    let read_mins = calculate_read_time(&event.content);
                    let zap_sum = zap_summary.read().clone();
                    let comment_count = *comment_count_sig.read();

                    // Quick one-click public NIP-84 highlight
                    let coord_qh = coord_str.clone();
                    let author_qh = author_pk.clone();
                    let tags_qh = hashtags.clone();
                    let on_quick_highlight = move |_| {
                        let Some(sel) = active_selection.peek().clone() else {
                            return;
                        };
                        if *quick_highlight_saving.peek() || coord_qh.is_empty() {
                            return;
                        }
                        quick_highlight_saving.set(true);
                        let c = coord_qh.clone();
                        let a = author_qh.clone();
                        let t = tags_qh.clone();
                        let toast_api = toast;
                        spawn(async move {
                            match nip84::create_article_highlight(
                                &sel.text,
                                &c,
                                &a,
                                sel.context.as_deref(),
                                None,
                                Some(HighlightColor::Gold),
                                t,
                                None,
                            )
                            .await
                            {
                                Ok(ev) => {
                                    if let Some(parsed) = nip84::parse_highlight(&ev) {
                                        let mut next = article_highlights.peek().clone();
                                        next.insert(0, parsed);
                                        article_highlights.set(next);
                                    }
                                    clear_browser_selection();
                                    active_selection.set(None);
                                    toast_api.success(
                                        "Highlighted".to_string(),
                                        ToastOptions::new()
                                            .description("Published public NIP-84 highlight".to_string())
                                            .duration(Duration::from_secs(2))
                                            .permanent(false),
                                    );
                                }
                                Err(e) => {
                                    toast_api.error(
                                        "Highlight failed".to_string(),
                                        ToastOptions::new()
                                            .description(e)
                                            .duration(Duration::from_secs(3))
                                            .permanent(false),
                                    );
                                }
                            }
                            quick_highlight_saving.set(false);
                        });
                    };

                    let naddr_quote = naddr.clone();
                    let on_quote_selection = move |_| {
                        let Some(sel) = active_selection.peek().clone() else {
                            return;
                        };
                        let quote_text = format!("> {}\n\nnostr:{naddr_quote}", sel.text.trim());
                        clear_browser_selection();
                        active_selection.set(None);
                        let _ = nav.push(crate::route_paths::note_new(Some(&(quote_text))));
                    };

                    let on_copy_selection = move |_| {
                        let Some(sel) = active_selection.peek().clone() else {
                            return;
                        };
                        let toast_api = toast;
                        spawn(async move {
                            if crate::platform::clipboard::copy_to_clipboard(&sel.text).await.is_ok() {
                                toast_api.success(
                                    "Copied".to_string(),
                                    ToastOptions::new()
                                        .description("Passage copied to clipboard".to_string())
                                        .duration(Duration::from_secs(2))
                                        .permanent(false),
                                );
                            }
                        });
                        clear_browser_selection();
                        active_selection.set(None);
                    };

                    #[cfg(feature = "ai_chat")]
                    let ask_ai_handler: Option<EventHandler<()>> = {
                        *ask_ai_ctx.borrow_mut() = Some((
                            title.clone(),
                            crate::utils::article_meta::get_summary(&event),
                            naddr.clone(),
                            author_pk.clone(),
                            read_mins,
                        ));
                        Some(on_ask_ai_cb)
                    };
                    #[cfg(not(feature = "ai_chat"))]
                    let ask_ai_handler: Option<EventHandler<()>> = None;

                    let coord_for_zap = event.coordinate().map(|c| Tag::coordinate(c.to_owned(), None));
                    let zap_extra_tags: Vec<Tag> = coord_for_zap.into_iter().collect();

                    rsx! {
                        PanelErrorBoundary { label: "article content",
                            div { class: "max-w-[1380px] mx-auto px-4 sm:px-6 lg:px-8 py-8 sm:py-10",
                                // Resume reading checkpoint toast pill
                                if let Some(saved_pct) = *resume_banner_pct.read() {
                                    div { class: "max-w-[68ch] mx-auto mb-6 px-4 py-2.5 rounded-full bg-blue-500/10 border border-blue-500/30 flex items-center justify-between gap-3 text-xs",
                                        span { class: "text-foreground font-medium",
                                            "Pick up where you left off ({saved_pct}% read)?"
                                        }
                                        div { class: "flex items-center gap-2 shrink-0",
                                            button {
                                                r#type: "button",
                                                class: "px-3 py-1 rounded-full bg-blue-500 text-white font-semibold cursor-pointer hover:opacity-95 transition",
                                                onclick: {
                                                    let el_id = article_dom_id.clone();
                                                    move |_| {
                                                        let _ = document::eval(&scroll_to_article_pct_script(&el_id, saved_pct));
                                                        resume_banner_pct.set(None);
                                                    }
                                                },
                                                "Resume"
                                            }
                                            button {
                                                r#type: "button",
                                                class: "text-muted-foreground hover:text-foreground cursor-pointer",
                                                onclick: move |_| resume_banner_pct.set(None),
                                                "Dismiss"
                                            }
                                        }
                                    }
                                }

                                // Asymmetric 3-column reading layout on xl:, centered editorial column otherwise
                                div {
                                    class: if show_left_rail && show_right_rail {
                                        "grid grid-cols-1 xl:grid-cols-[210px_minmax(0,1fr)_260px] gap-8 xl:gap-10 items-start"
                                    } else if show_left_rail {
                                        "grid grid-cols-1 xl:grid-cols-[210px_minmax(0,1fr)] gap-8 xl:gap-10 items-start"
                                    } else if show_right_rail {
                                        "grid grid-cols-1 xl:grid-cols-[minmax(0,1fr)_260px] gap-8 xl:gap-10 items-start"
                                    } else {
                                        "block"
                                    },

                                    // Left sticky Table of Contents rail (desktop xl:)
                                    if show_left_rail {
                                        aside { class: "hidden xl:block sticky top-20 max-h-[calc(100vh-7rem)] overflow-y-auto scrollbar-minimal pr-2",
                                            ArticleTocList {
                                                headings: headings_list.clone(),
                                                active_heading: active_heading.read().clone(),
                                            }
                                        }
                                    }

                                    // Center Editorial Column
                                    article {
                                        id: "{article_dom_id}",
                                        class: "{measure_cls} w-full mx-auto min-w-0",
                                        ArticleEditorialHero {
                                            event: event.clone(),
                                            read_time_mins: read_mins,
                                            total_zap_sats: zap_sum.total_sats,
                                            on_open_zap: move |_| show_zap_modal.set(true),
                                            on_open_share: move |_| show_share_modal.set(true),
                                            on_open_trust_sheet: move |_| show_trust_sheet.set(true),
                                        }

                                        ArticleContent {
                                            content: event.content.clone(),
                                            content_warning,
                                            title: Some(title.clone()),
                                            highlights: inline_highlight_spans,
                                            prose_class: Some(prose_cls),
                                            prose_style: Some(prose_style),
                                            container_id: Some(prose_dom_id.clone()),
                                            author_pubkey: Some(author_pk.clone()),
                                            on_headings_ready: Some(on_headings_ready),
                                            on_highlight_click: Some(on_inline_hl_click),
                                        }

                                        ArticleEngagementBar {
                                            event: event.clone(),
                                            naddr: naddr.clone(),
                                            comment_count,
                                            zap_summary: zap_sum.clone(),
                                            on_open_zap: move |_| show_zap_modal.set(true),
                                            on_open_share: move |_| show_share_modal.set(true),
                                            on_open_comment: move |_| show_comment_composer.set(true),
                                        }

                                        ArticleAuthorFooter {
                                            author_pubkey: author_pk.clone(),
                                            current_identifier: identifier.clone(),
                                            on_open_zap: move |_| show_zap_modal.set(true),
                                        }

                                        // NIP-22 Comments Section
                                        section { class: "mt-10 pt-8 border-t border-border",
                                            CoordinateCommentsSection {
                                                root: event.clone(),
                                                coordinate: event.coordinate(),
                                                pending_reply: Some(pending_comment_reply),
                                                on_count_change: move |c: usize| {
                                                    comment_count_sig.set(c);
                                                },
                                                cached_muted_posts: cached_muted_posts.read().clone(),
                                                cached_blocked_users: cached_blocked_users.read().clone(),
                                                cached_muted_words: cached_muted_words.read().clone(),
                                                trailing: Some(rsx! {
                                                    button {
                                                        r#type: "button",
                                                        class: "px-4 py-2 rounded-full bg-gradient-to-r from-blue-500 to-blue-600 text-white text-xs sm:text-sm font-semibold shadow-sm hover:opacity-95 transition inline-flex items-center gap-2 cursor-pointer",
                                                        onclick: move |_| show_comment_composer.set(true),
                                                        MessageCircleIcon { class: "w-4 h-4".to_string(), filled: false }
                                                        span { "Add Comment" }
                                                    }
                                                }),
                                            }
                                        }
                                    }

                                    // Right sticky NIP-84 Highlights rail (desktop xl:)
                                    if show_right_rail {
                                        aside { class: "hidden xl:block sticky top-20 max-h-[calc(100vh-7rem)] overflow-y-auto scrollbar-minimal pl-2",
                                            ArticleHighlightsPanel {
                                                highlights: highlights_list.clone(),
                                                loading: *highlights_loading.read(),
                                                filter: highlights_filter,
                                                active_highlight_id: active_highlight_id.read().clone(),
                                                on_jump_to_highlight,
                                            }
                                        }
                                    }
                                }
                            }

                            // Floating text-selection toolbar (NIP-84 Highlight / Note / Quote / Copy)
                            if let Some(ref sel) = *active_selection.read()
                                && !*show_highlight_modal.read()
                            {
                                ArticleSelectionToolbar {
                                    selection: sel.clone(),
                                    quick_saving: *quick_highlight_saving.read(),
                                    on_quick_highlight,
                                    on_annotate: move |_| show_highlight_modal.set(true),
                                    on_quote: on_quote_selection,
                                    on_copy: on_copy_selection,
                                    on_ask_ai: ask_ai_handler,
                                    on_clear: move |_| {
                                        clear_browser_selection();
                                        active_selection.set(None);
                                    },
                                }
                            }

                            // Mobile/Tablet Table of Contents Sheet (< xl:)
                            if *mobile_toc_open.read() && !headings_list.is_empty() {
                                Sheet {
                                    open: true,
                                    class: "xl:hidden",
                                    on_open_change: move |open: bool| {
                                        if !open {
                                            mobile_toc_open.set(false);
                                        }
                                    },
                                    SheetContent {
                                        side: SheetSide::Bottom,
                                        class: "bg-card max-h-[70vh] rounded-t-3xl border-t border-border p-5 overflow-y-auto scrollbar-styled".to_string(),
                                        aria_label: "Article table of contents",
                                        SheetTitle { class: "sr-only", "Table of Contents" }
                                        SheetDescription { class: "sr-only", "Jump to a section in this article" }
                                        ArticleTocList {
                                            headings: headings_list.clone(),
                                            active_heading: active_heading.read().clone(),
                                            on_select: move |_| mobile_toc_open.set(false),
                                        }
                                    }
                                }
                            }

                            // Mobile/Tablet Highlights Sheet (< xl:)
                            if *mobile_highlights_open.read() {
                                Sheet {
                                    open: true,
                                    class: "xl:hidden",
                                    on_open_change: move |open: bool| {
                                        if !open {
                                            mobile_highlights_open.set(false);
                                        }
                                    },
                                    SheetContent {
                                        side: SheetSide::Bottom,
                                        class: "bg-card max-h-[75vh] rounded-t-3xl border-t border-border p-5 overflow-y-auto scrollbar-styled".to_string(),
                                        aria_label: "Article highlights",
                                        SheetTitle { class: "sr-only", "Article Highlights" }
                                        SheetDescription { class: "sr-only", "Community and personal NIP-84 highlights on this article" }
                                        ArticleHighlightsPanel {
                                            highlights: highlights_list.clone(),
                                            loading: *highlights_loading.read(),
                                            filter: highlights_filter,
                                            active_highlight_id: active_highlight_id.read().clone(),
                                            on_jump_to_highlight,
                                        }
                                    }
                                }
                            }

                            // Reading Display Modal (`Aa`)
                            if *show_display_modal.read() {
                                ArticleDisplayModal {
                                    on_close: move |_| show_display_modal.set(false),
                                }
                            }

                            // NIP-84 Highlight with Color & Note Modal
                            if *show_highlight_modal.read()
                                && let Some(ref sel) = *active_selection.read()
                                && !coord_str.is_empty()
                            {
                                ArticleHighlightModal {
                                    selection: sel.clone(),
                                    article_title: title.clone(),
                                    coordinate: coord_str.clone(),
                                    author_pubkey: author_pk.clone(),
                                    hashtags: hashtags.clone(),
                                    on_created: move |hl: Highlight| {
                                        let mut next = article_highlights.peek().clone();
                                        next.insert(0, hl);
                                        article_highlights.set(next);
                                        clear_browser_selection();
                                        active_selection.set(None);
                                    },
                                    on_close: move |_| {
                                        show_highlight_modal.set(false);
                                    },
                                }
                            }

                            if *show_comment_composer.read() {
                                ReplyComposer {
                                    target: event.clone(),
                                    root_event: None,
                                    on_close: move |_| show_comment_composer.set(false),
                                    on_success: move |comment_event: NostrEvent| {
                                        show_comment_composer.set(false);
                                        pending_comment_reply.set(Some(comment_event));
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
                                        .unwrap_or_else(|| truncate_pubkey(&author_pk));
                                    let lud16 = meta.as_ref().and_then(|m| m.lud16.clone());
                                    let lud06 = meta.as_ref().and_then(|m| m.lud06.clone());
                                    let ev_refresh_zaps = event.clone();
                                    rsx! {
                                        ZapModal {
                                            recipient_pubkey: author_pk.clone(),
                                            recipient_name,
                                            lud16,
                                            lud06,
                                            event_id: Some(event_id_hex.clone()),
                                            extra_tags: zap_extra_tags,
                                            zap_splits: nostrblue_protocol::zap_splits::parse_zap_splits(event.tags.as_slice()),
                                            zapraiser_target_sats: nostrblue_protocol::zap_splits::parse_zapraiser_sats(event.tags.as_slice()),
                                            zapraiser_raised_sats: zap_sum.total_sats,
                                            on_success: move |_| {
                                                let ev_c = ev_refresh_zaps.clone();
                                                let stamp = zaps_guard.bump();
                                                spawn(async move {
                                                    crate::platform::timer::sleep_ms(1200).await;
                                                    let summary = fetch_verified_article_zaps(&ev_c).await;
                                                    if !zaps_guard.is_stale(stamp) {
                                                        zap_summary.set(summary);
                                                    }
                                                });
                                            },
                                            on_close: move |_| show_zap_modal.set(false),
                                        }
                                    }
                                }
                            }

                            if *show_share_modal.read() {
                                ShareModal {
                                    target: ShareTarget::event(&event, None),
                                    on_close: move |_| show_share_modal.set(false),
                                }
                            }

                            if *show_trust_sheet.read() {
                                {
                                    let trust_name = author_metadata
                                        .read()
                                        .as_ref()
                                        .and_then(crate::stores::profiles::display_name_or_name)
                                        .unwrap_or_else(|| truncate_pubkey(&author_pk));
                                    rsx! {
                                        ProfileTrustSheet {
                                            open: show_trust_sheet,
                                            pubkey_hex: author_pk.clone(),
                                            display_name: trust_name,
                                            ore_stats,
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            } else {
                div { class: "max-w-xl mx-auto py-16 px-4 text-center space-y-3",
                    div { class: "w-12 h-12 rounded-full bg-muted text-muted-foreground flex items-center justify-center mx-auto",
                        BookOpenIcon { class: "w-6 h-6".to_string() }
                    }
                    ViewerNotFound {
                        what: "Article".to_string(),
                        picture: String::new(),
                        back_to: Some(crate::route_paths::articles().into()),
                        back_label: "Back to Articles".to_string(),
                    }
                }
            }
        }
    }
}
