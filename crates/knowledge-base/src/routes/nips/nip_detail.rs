use crate::components::icons::{
    AlertTriangleIcon, ArrowLeftIcon, EditIcon, ExternalLinkIcon, InfoIcon, MessageCircleIcon,
    RefreshIcon, ShareIcon, ZapIcon,
};
#[cfg(feature = "ai_chat")]
use crate::components::icons::SparklesIcon;
use crate::components::viewers::article_viewer::toc_rail::{
    scroll_tracker_script, ArticleScrollTelemetry, ArticleTocList,
};
use crate::components::content_menu::{ContentMenu, ContentMenuType};
use crate::components::{
    ArticleContent, AsciiDocContent, CoordinateCommentsSection, EventReactionButton, Nip05Badge,
    NoteFollowReportBanner, ProfileTrustBadge, ProfileTrustSheet, ReplyComposer, ShareKind,
    ShareModal, ShareTarget, UserAvatar, ZapModal,
};
use crate::hooks::{
    use_author_metadata, use_mute_block_cache, use_stale_guard, use_viewer_event, ViewerEventRef,
};
#[cfg(feature = "ai_chat")]
use nostrblue_core::lifecycle::{
    open_quick_ai_payload as open_quick_ai, AiContextKind, AiQuickPrompt,
    QuickAiPayload as AiContextPayload,
};
use crate::stores::{auth_store, nostr_client};
use crate::utils::format::format_npub_short;
use crate::utils::markdown::ArticleHeading;
use crate::utils::nips_registry::registry::{
    self, SpecStatus, SpecType, SupportedSpec,
};
use crate::utils::parsing::asciidoc::{detect_content_format, ContentFormat};
use dioxus::prelude::*;
use nostr::event::Event as NostrEvent;
use nostr_sdk::prelude::Coordinate;

const SPEC_BODY_EL_ID: &str = "nb-spec-document-body";

/// Format a Unix timestamp as `"Month DD, YYYY"` using chrono (never `Utc::now()`).
fn format_event_date(ts_secs: u64) -> String {
    chrono::DateTime::from_timestamp(ts_secs as i64, 0)
        .map(|dt| dt.format("%B %d, %Y").to_string())
        .unwrap_or_else(|| "Unknown date".to_string())
}

fn format_count(n: usize) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}K", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

/// Interactive engagement row for a live `kind 30817` custom NIP.
#[component]
fn CustomNipEngagementBar(
    event: NostrEvent,
    comment_count: usize,
    on_reply: EventHandler<()>,
    on_zap: EventHandler<()>,
    on_share: EventHandler<()>,
) -> Element {
    let has_signer = *nostr_client::HAS_SIGNER.read();

    rsx! {
        div { class: "flex items-center flex-wrap gap-2 py-3.5 border-y border-border/70 my-6",
            EventReactionButton {
                event_id: event.id.to_hex(),
                author_pubkey: event.pubkey.to_hex(),
                has_signer,
                pill_style: true,
            }
            button {
                r#type: "button",
                class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-full text-sm font-medium bg-muted/50 text-foreground hover:bg-accent transition cursor-pointer",
                onclick: move |_| on_reply.call(()),
                MessageCircleIcon { class: "w-4 h-4".to_string() }
                span { "{format_count(comment_count)}" }
            }
            button {
                r#type: "button",
                class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-full text-sm font-medium bg-muted/50 text-foreground hover:bg-accent transition cursor-pointer",
                onclick: move |_| on_zap.call(()),
                ZapIcon { class: "w-4 h-4 text-amber-500".to_string() }
                span { "Zap" }
            }
            button {
                r#type: "button",
                class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-full text-sm font-medium bg-muted/50 text-foreground hover:bg-accent transition cursor-pointer ml-auto",
                onclick: move |_| on_share.call(()),
                ShareIcon { class: "w-4 h-4".to_string() }
                span { "Share" }
            }
        }
    }
}

/// Protocol specification detail page — renders bundled NIPs/NBIPs/Community/NUTs/BUDs/NKBIPs/DIPs/Market
/// specs as well as live `kind 30817` custom NIPs from Nostr relays.
#[component]
pub fn NipDetail(nip_id: String) -> Element {
    let is_naddr = nip_id.starts_with("naddr");
    let matched_spec: Option<&'static SupportedSpec> = registry::find(&nip_id);

    // For live naddr specs, use unified 3-stage viewer resolution (cache -> DB -> hinted SWR).
    let viewer_target = if is_naddr {
        Some(ViewerEventRef::Naddr(nip_id.clone()))
    } else {
        None
    };
    let viewer = use_viewer_event(viewer_target, None);

    // Bundled local markdown state (primary for registry specs; offline fallback for Community naddr specs).
    let mut bundled_content = use_signal(|| None::<String>);
    let mut bundled_loading = use_signal(|| !is_naddr);
    let mut bundled_error = use_signal(|| None::<String>);
    let load_stale = use_stale_guard();

    // Live-update check for bundled specs with `spec.event` (NKBIPs & NBIP-01).
    let mut checking_live = use_signal(|| false);
    let mut live_update_event = use_signal(|| None::<NostrEvent>);
    let mut live_check_status = use_signal(|| None::<String>);
    let mut viewing_live_revision = use_signal(|| false);
    let live_check_stale = use_stale_guard();

    // Headings + scroll-spy state for sticky `xl:` ToC.
    let mut headings = use_signal(Vec::<ArticleHeading>::new);
    let mut active_heading = use_signal(|| None::<String>);

    // UI modals & drawers.
    let mut show_comment_composer = use_signal(|| false);
    let mut show_share_modal = use_signal(|| false);
    let mut show_zap_modal = use_signal(|| false);
    let mut show_trust_sheet = use_signal(|| false);
    let trust_ore_stats = use_signal(|| None);

    let (cached_muted_posts, cached_blocked_users, cached_muted_words) = use_mute_block_cache();
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let current_user_pubkey = auth_store::get_pubkey();

    // Load bundled snapshot for non-naddr registry specs OR as offline fallback for Community naddr specs.
    let nip_id_for_load = nip_id.clone();
    use_effect(use_reactive(&nip_id_for_load, move |id| {
        let token = load_stale.bump();
        let _ = live_check_stale.bump();
        checking_live.set(false);
        bundled_content.set(None);
        bundled_error.set(None);
        live_update_event.set(None);
        live_check_status.set(None);
        viewing_live_revision.set(false);
        headings.set(Vec::new());
        active_heading.set(None);

        let spec = registry::find(&id);
        if id.starts_with("naddr") {
            // Preload local archive snapshot for Community / NBIP naddr specs so offline fallback is instant.
            bundled_loading.set(false);
            if let Some(s) = spec
                && s.notes_file.is_some()
            {
                spawn(async move {
                    if let Ok(Some(text)) = registry::load_spec_notes(s).await
                        && !load_stale.is_stale(token)
                    {
                        bundled_content.set(Some(text));
                    }
                });
            }
            return;
        }

        let Some(s) = spec else {
            bundled_error.set(Some(format!("Unknown specification: {id}")));
            bundled_loading.set(false);
            return;
        };
        bundled_loading.set(true);
        spawn(async move {
            match registry::load_spec_notes(s).await {
                Ok(content) => {
                    if !load_stale.is_stale(token) {
                        bundled_content.set(content);
                        bundled_loading.set(false);
                    }
                }
                Err(e) => {
                    log::warn!("Failed to load bundled spec notes for {}: {}", s.badge(), e);
                    if !load_stale.is_stale(token) {
                        bundled_error.set(Some(e));
                        bundled_loading.set(false);
                    }
                }
            }
        });
    }));

    // Scroll-spy telemetry for sticky ToC (single active eval listener; cancelled on update/unmount).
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
        let script = scroll_tracker_script(SPEC_BODY_EL_ID, &ids);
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

    let scroll_task_drop = scroll_task.clone();
    use_drop(move || {
        if let Some(prev) = scroll_task_drop.borrow_mut().take() {
            prev.cancel();
        }
        let _ = document::eval(
            "if (window.__nbArticleScrollCleanup) { try { window.__nbArticleScrollCleanup(); } catch(_){} }",
        );
    });

    // Derive active event (live custom NIP) and comment thread signals.
    let custom_event_opt = viewer.event.read().clone();
    let mut comment_count_sig = use_signal(|| 0usize);
    let mut pending_comment_reply = use_signal(|| None::<NostrEvent>);

    let author_pubkey = custom_event_opt
        .as_ref()
        .map(|e| e.pubkey.to_hex())
        .unwrap_or_default();
    let author_metadata = use_author_metadata(author_pubkey.clone());
    let author_display = if !author_pubkey.is_empty() {
        author_metadata
            .read()
            .as_ref()
            .and_then(crate::stores::profiles::display_name_or_name)
            .unwrap_or_else(|| format_npub_short(&author_pubkey))
    } else {
        String::new()
    };
    let author_picture = author_metadata
        .read()
        .as_ref()
        .and_then(|m| m.picture.clone());
    let author_nip05 = author_metadata
        .read()
        .as_ref()
        .and_then(|m| m.nip05.clone())
        .filter(|s| !s.trim().is_empty());
    let author_lud16 = author_metadata
        .read()
        .as_ref()
        .and_then(|m| m.lud16.clone());
    let author_lud06 = author_metadata
        .read()
        .as_ref()
        .and_then(|m| m.lud06.clone());
    let is_own_nip = !author_pubkey.is_empty()
        && current_user_pubkey
            .as_deref()
            .is_some_and(|me| me.eq_ignore_ascii_case(&author_pubkey));

    // Determine whether we're showing the offline archived fallback for a Community naddr spec.
    let using_offline_fallback = is_naddr
        && custom_event_opt.is_none()
        && !*viewer.loading.read()
        && bundled_content.read().is_some();

    // Effective rendered body, title, spec_source, and upstream URL.
    let active_body: Option<String> = if *viewing_live_revision.read() {
        live_update_event
            .read()
            .as_ref()
            .map(|e| e.content.clone())
            .or_else(|| bundled_content.read().clone())
    } else if is_naddr {
        custom_event_opt
            .as_ref()
            .map(|e| e.content.clone())
            .or_else(|| bundled_content.read().clone())
    } else {
        bundled_content.read().clone()
    };

    let display_title = if let Some(ev) = custom_event_opt.as_ref() {
        ev.tags
            .iter()
            .find(|t| t.kind() == "title")
            .and_then(|t| t.content().map(str::to_string))
            .or_else(|| matched_spec.map(|s| format!("{}: {}", s.badge(), s.title)))
            .unwrap_or_else(|| "Custom NIP".to_string())
    } else if let Some(spec) = matched_spec {
        format!("{}: {}", spec.badge(), spec.title)
    } else {
        "Specification".to_string()
    };

    let spec_source_type: Option<SpecType> = matched_spec.map(|s| s.spec_type);

    let upstream_url: Option<String> = matched_spec.and_then(|s| s.canonical_upstream_url());

    let custom_related_kinds: Vec<String> = custom_event_opt
        .as_ref()
        .map(|ev| {
            ev.tags
                .iter()
                .filter(|t| t.kind() == "k")
                .filter_map(|t| {
                    let slice = t.as_slice();
                    let num = slice.get(1)?;
                    if let Some(name) = slice.get(2).filter(|n| !n.trim().is_empty()) {
                        Some(format!("{num} · {name}"))
                    } else {
                        Some(num.to_string())
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    let is_loading = if is_naddr {
        *viewer.loading.read() && custom_event_opt.is_none()
    } else {
        *bundled_loading.read()
    };

    let fatal_error: Option<String> = if is_naddr {
        if custom_event_opt.is_none() && !*viewer.loading.read() && bundled_content.read().is_none()
        {
            Some(
                viewer
                    .error
                    .read()
                    .clone()
                    .unwrap_or_else(|| "Custom NIP not found on connected relays.".to_string()),
            )
        } else {
            None
        }
    } else {
        bundled_error.read().clone()
    };

    let on_headings_ready = use_callback(move |list: Vec<ArticleHeading>| {
        headings.set(list);
    });

    // Handle "Ask AI" (gated behind `#[cfg(feature = "ai_chat")]`).
    #[cfg(feature = "ai_chat")]
    let ai_title = display_title.clone();
    #[cfg(feature = "ai_chat")]
    let ai_nip_id = nip_id.clone();
    #[cfg(feature = "ai_chat")]
    let ai_body_preview = active_body.clone().unwrap_or_default();
    #[cfg(feature = "ai_chat")]
    let ai_impl_notes = matched_spec.and_then(|s| s.impl_notes).unwrap_or("");
    #[cfg(feature = "ai_chat")]
    let ai_kinds = matched_spec.and_then(|s| s.kinds).unwrap_or("");

    let headings_snapshot = headings.read().clone();
    let has_toc = headings_snapshot.len() >= 2;
    let body_format = active_body
        .as_deref()
        .map(detect_content_format)
        .unwrap_or(ContentFormat::Markdown);

    let nip_id_for_share = nip_id.clone();
    let share_title = display_title.clone();

    rsx! {
        div { class: "min-h-dynamic-screen pb-mobile-shell sm:pb-safe-player",
            // 52px frosted sticky header (Section 8A)
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
                div { class: "h-[52px] px-3 sm:px-4 flex items-center gap-2",
                    Link {
                        to: crate::route_paths::nips_home(),
                        aria_label: "Back to Protocol Docs",
                        class: "p-2 -ml-1 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition shrink-0",
                        ArrowLeftIcon { class: "w-5 h-5".to_string() }
                    }
                    h1 { class: "nb-font-editorial text-base sm:text-lg font-bold tracking-tight text-foreground truncate flex-1",
                        "{display_title}"
                    }
                    if let Some(ref url) = upstream_url {
                        a {
                            href: "{url}",
                            target: "_blank",
                            rel: "noopener noreferrer",
                            class: "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-full text-xs font-medium bg-muted/60 text-foreground hover:bg-accent border border-border/60 transition shrink-0",
                            span { class: "hidden sm:inline", "Official Spec" }
                            ExternalLinkIcon { class: "w-3.5 h-3.5".to_string() }
                        }
                    }
                    {
                        #[cfg(feature = "ai_chat")]
                        {
                            let t = ai_title.clone();
                            let id = ai_nip_id.clone();
                            let body = ai_body_preview.clone();
                            let notes = ai_impl_notes.to_string();
                            let kinds = ai_kinds.to_string();
                            rsx! {
                                button {
                                    r#type: "button",
                                    title: "Ask AI about this specification",
                                    class: "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-full text-xs font-medium bg-primary/10 text-primary hover:bg-primary/20 border border-primary/20 transition shrink-0 cursor-pointer",
                                    onclick: move |_| {
                                        let excerpt: String = body.chars().take(400).collect();
                                        let trimmed_body: String = body.chars().take(8000).collect();
                                        let sys = format!(
                                            "Protocol Specification: {t}\nKinds: {kinds}\nnostr.blue implementation notes: {notes}\n\nSpecification text:\n{trimmed_body}"
                                        );
                                        open_quick_ai(AiContextPayload {
                                            kind: AiContextKind::Spec,
                                            title: t.clone(),
                                            subtitle: if kinds.is_empty() { None } else { Some(format!("Kinds: {kinds}")) },
                                            excerpt,
                                            system_context: sys,
                                            source_path: Some(if id.starts_with("naddr") {
                                                crate::route_paths::address(&id)
                                            } else {
                                                crate::route_paths::nip_detail(&id)
                                            }),
                                            suggested_prompts: vec![
                                                AiQuickPrompt::new("Summarize spec", "Give a clear, concise summary of this protocol specification and its main rules."),
                                                AiQuickPrompt::new("Show event JSON", "Show a complete, valid example Nostr event JSON for this specification with annotated tags."),
                                                AiQuickPrompt::new("How nostr.blue uses it", "Explain how nostr.blue implements or extends this specification."),
                                                AiQuickPrompt::new("Edge cases & security", "Highlight the most important edge cases, interoperability pitfalls, and security considerations in this spec."),
                                            ],
                                            auto_prompt: None,
                                        });
                                    },
                                    SparklesIcon { class: "w-3.5 h-3.5".to_string() }
                                    span { class: "hidden sm:inline", "Ask AI" }
                                }
                            }
                        }
                        #[cfg(not(feature = "ai_chat"))]
                        {
                            rsx! {}
                        }
                    }
                    button {
                        r#type: "button",
                        aria_label: "Share specification",
                        class: "p-2 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition shrink-0 cursor-pointer",
                        onclick: move |_| show_share_modal.set(true),
                        ShareIcon { class: "w-4.5 h-4.5".to_string() }
                    }
                }
            }

            if is_loading {
                div { class: "max-w-4xl mx-auto px-4 py-8 space-y-4 animate-pulse",
                    div { class: "h-7 bg-muted rounded-lg w-2/3" }
                    div { class: "h-4 bg-muted rounded w-1/3" }
                    div { class: "h-24 bg-muted rounded-2xl w-full" }
                    div { class: "space-y-2.5 pt-2",
                        div { class: "h-4 bg-muted rounded w-full" }
                        div { class: "h-4 bg-muted rounded w-11/12" }
                        div { class: "h-4 bg-muted rounded w-4/5" }
                    }
                }
            } else if let Some(ref err) = fatal_error {
                div { class: "max-w-3xl mx-auto px-4 py-12",
                    div { class: "rounded-2xl p-6 bg-destructive/10 border border-destructive/30 text-center space-y-4",
                        div { class: "nb-orb-surface w-12 h-12 mx-auto rounded-2xl flex items-center justify-center text-destructive",
                            AlertTriangleIcon { class: "w-6 h-6".to_string() }
                        }
                        div { class: "space-y-1",
                            h2 { class: "text-lg font-semibold text-foreground",
                                "Could Not Load Specification"
                            }
                            p { class: "text-sm text-muted-foreground", "{err}" }
                        }
                        div { class: "flex items-center justify-center gap-2",
                            if is_naddr {
                                button {
                                    r#type: "button",
                                    class: "px-4 py-2 rounded-full bg-muted text-foreground hover:bg-accent text-sm font-medium transition cursor-pointer",
                                    onclick: move |_| viewer.refresh.call(()),
                                    "Retry"
                                }
                            }
                            Link {
                                to: crate::route_paths::nips_home(),
                                class: "px-4 py-2 rounded-full bg-primary text-primary-foreground hover:bg-primary/90 text-sm font-medium transition",
                                "Back to Protocol Docs"
                            }
                        }
                    }
                }
            } else {
                div {
                    class: if has_toc {
                        "max-w-6xl mx-auto px-4 py-6 xl:grid xl:grid-cols-[minmax(0,1fr)_240px] xl:gap-8 items-start"
                    } else {
                        "max-w-4xl mx-auto px-4 py-6"
                    },
                    main { class: "min-w-0",
                        // Offline archive fallback notice for Community `naddr` specs
                        if using_offline_fallback {
                            div { class: "mb-4 rounded-2xl bg-amber-500/10 border border-amber-500/25 px-4 py-3 flex items-center justify-between gap-3 text-sm",
                                div { class: "flex items-center gap-2.5 text-amber-800 dark:text-amber-200",
                                    InfoIcon { class: "w-4 h-4 shrink-0".to_string() }
                                    span { "Archived snapshot · live relay event currently unavailable." }
                                }
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-xs font-medium bg-background/80 border border-border text-foreground hover:bg-accent transition shrink-0 cursor-pointer",
                                    onclick: move |_| viewer.refresh.call(()),
                                    RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Retry"
                                }
                            }
                        }

                        // Author header for live `kind 30817` events
                        if let Some(ev) = custom_event_opt.as_ref() {
                            div { class: "mb-5 space-y-3 pb-5 border-b border-border/70",
                                NoteFollowReportBanner { event_id: ev.id.to_hex() }
                                div { class: "flex items-center gap-3 flex-wrap",
                                    Link {
                                        to: crate::route_paths::profile(&(author_pubkey.clone())),
                                        class: "shrink-0",
                                        UserAvatar {
                                            picture: author_picture.clone(),
                                            name: author_display.clone(),
                                            class: "w-11 h-11 rounded-full".to_string(),
                                            author_pubkey: Some(author_pubkey.clone()),
                                        }
                                    }
                                    div { class: "flex-1 min-w-0",
                                        div { class: "flex items-center gap-2 flex-wrap",
                                            Link {
                                                to: crate::route_paths::profile(&(author_pubkey.clone())),
                                                class: "font-semibold text-foreground hover:text-primary transition truncate",
                                                "{author_display}"
                                            }
                                            if let Some(ref nip05) = author_nip05 {
                                                Nip05Badge {
                                                    pubkey: author_pubkey.clone(),
                                                    nip05: nip05.clone(),
                                                    show_address: false,
                                                }
                                            }
                                            ProfileTrustBadge {
                                                pubkey_hex: author_pubkey.clone(),
                                                is_own_profile: is_own_nip,
                                                on_open_sheet: move |_| show_trust_sheet.set(true),
                                            }
                                        }
                                        p { class: "text-xs text-muted-foreground mt-0.5",
                                            "Kind 30817 · Updated {format_event_date(ev.created_at.as_secs())}"
                                        }
                                    }
                                    div { class: "flex items-center gap-1.5 shrink-0",
                                        if is_own_nip {
                                            Link {
                                                to: crate::route_paths::nip_new(Some(&(nip_id.clone()))),
                                                class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium bg-muted/70 text-foreground hover:bg-accent border border-border/60 transition",
                                                EditIcon { class: "w-3.5 h-3.5".to_string() }
                                                "Edit"
                                            }
                                        }
                                        ContentMenu {
                                            content_type: ContentMenuType::Article,
                                            author_pubkey: author_pubkey.clone(),
                                            naddr: nip_id.clone(),
                                            event_id: Some(ev.id.to_hex()),
                                            title: Some(display_title.clone()),
                                        }
                                    }
                                }
                                if !custom_related_kinds.is_empty() {
                                    div { class: "flex flex-wrap items-center gap-1.5 pt-1",
                                        span { class: "text-xs text-muted-foreground mr-1", "Defines kinds:" }
                                        for k in custom_related_kinds.iter() {
                                            span {
                                                key: "ck-{k}",
                                                class: "px-2 py-0.5 rounded-md bg-muted/70 text-muted-foreground font-mono text-xs",
                                                "{k}"
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        // Registry metadata strip (kinds chips) when not already shown via custom NIP header
                        if custom_event_opt.is_none()
                            && let Some(spec) = matched_spec
                            && let Some(kinds) = spec.kinds
                        {
                            div { class: "mb-4 flex flex-wrap items-center gap-1.5",
                                span { class: "text-xs font-medium text-muted-foreground mr-1", "Defines:" }
                                for k in kinds.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                                    span {
                                        key: "rk-{k}",
                                        class: "px-2 py-0.5 rounded-md bg-muted/70 text-muted-foreground font-mono text-xs",
                                        "{k}"
                                    }
                                }
                            }
                        }

                        // Legacy / Superseded or External Draft banner
                        if let Some(spec) = matched_spec {
                            match spec.status {
                                SpecStatus::Unrecommended { replacement_route, note } => rsx! {
                                    div { class: "mb-4 rounded-2xl bg-amber-500/10 border border-amber-500/25 p-4 flex items-start gap-3 text-sm",
                                        AlertTriangleIcon { class: "w-5 h-5 text-amber-600 dark:text-amber-400 shrink-0 mt-0.5".to_string() }
                                        div { class: "space-y-2 flex-1",
                                            div { class: "flex items-center gap-2 flex-wrap",
                                                span { class: "font-semibold text-foreground", "Legacy / Upstream Unrecommended" }
                                            }
                                            p { class: "text-muted-foreground leading-relaxed", "{note}" }
                                            div { class: "flex flex-wrap gap-2",
                                                if let Some(rep) = replacement_route {
                                                    if let Some(target_spec) = registry::find(rep) {
                                                        Link {
                                                            to: crate::route_paths::nip_detail(&(target_spec.route_id())),
                                                            class: "inline-flex items-center gap-1.5 px-3 py-1 rounded-full text-xs font-medium bg-background/85 border border-border text-primary hover:border-primary/50 transition",
                                                            "View modern replacement: {target_spec.badge()} ({target_spec.title}) →"
                                                        }
                                                    }
                                                }
                                                if spec.spec_type == SpecType::Nip && spec.number == "EE" {
                                                    a {
                                                        href: "https://github.com/marmot-protocol/marmot",
                                                        target: "_blank",
                                                        rel: "noopener noreferrer",
                                                        class: "inline-flex items-center gap-1 px-3 py-1 rounded-full text-xs font-medium bg-background/85 border border-border text-primary hover:border-primary/50 transition",
                                                        span { "Marmot Protocol Spec" }
                                                        ExternalLinkIcon { class: "w-3 h-3".to_string() }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                },
                                SpecStatus::DraftExternal { note } => rsx! {
                                    div { class: "mb-4 rounded-2xl bg-sky-500/10 border border-sky-500/25 px-4 py-3 flex items-start gap-2.5 text-sm",
                                        InfoIcon { class: "w-4.5 h-4.5 text-sky-600 dark:text-sky-400 shrink-0 mt-0.5".to_string() }
                                        p { class: "text-muted-foreground",
                                            span { class: "font-semibold text-foreground mr-1.5", "External Draft:" }
                                            "{note}"
                                        }
                                    }
                                },
                                SpecStatus::Active => rsx! {},
                            }
                        }

                        // "How nostr.blue implements this" callout card
                        if let Some(spec) = matched_spec
                            && let Some(notes) = spec.impl_notes
                        {
                            div { class: "mb-5 rounded-2xl bg-primary/6 border border-primary/20 p-4 space-y-2 text-sm",
                                div { class: "flex items-center gap-2 font-semibold text-foreground",
                                    InfoIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                                    span { "How nostr.blue implements this" }
                                }
                                p { class: "text-muted-foreground leading-relaxed", "{notes}" }
                                if spec.spec_type == SpecType::Nip && spec.number == "52" {
                                    Link {
                                        to: crate::route_paths::nip_detail("nbip-02"),
                                        class: "inline-flex items-center gap-1 text-xs font-medium text-primary hover:underline",
                                        "Read NBIP-02: Calendar Extensions →"
                                    }
                                } else if spec.spec_type == SpecType::Nip && spec.number == "78" {
                                    Link {
                                        to: crate::route_paths::nip_detail("nbip-03"),
                                        class: "inline-flex items-center gap-1 text-xs font-medium text-primary hover:underline",
                                        "Read NBIP-03: Unified Encrypted Client Preferences →"
                                    }
                                } else if spec.spec_type == SpecType::Nip && spec.number == "23" {
                                    Link {
                                        to: crate::route_paths::nip_detail("community-recipes"),
                                        class: "inline-flex items-center gap-1 text-xs font-medium text-primary hover:underline",
                                        "Read Community: Recipes →"
                                    }
                                }
                            }
                        }

                        // NKBIP / NBIP Live-Event Strip (`spec.event.is_some()`)
                        if !is_naddr
                            && let Some(spec) = matched_spec
                            && let Some(event_naddr) = spec.event
                        {
                            {
                                let nkbip_meta = if spec.spec_type == SpecType::Nkbip {
                                    registry::find_nkbip_catalog(spec.number)
                                } else {
                                    None
                                };
                                let live_kind_label = nkbip_meta
                                    .map(|e| format!("kind {}", e.spec_kind))
                                    .unwrap_or_else(|| "kind 30817".to_string());
                                let mirror_label = nkbip_meta
                                    .map(|e| if e.spec_kind == 30817 { "NostrHub" } else { "Wikistr (imwald.eu)" })
                                    .unwrap_or("NostrHub");
                                let mirror_url = nkbip_meta
                                    .map(|e| e.web_mirror.to_string())
                                    .unwrap_or_else(|| format!("https://nostrhub.io/{event_naddr}"));
                                let addr_for_check = event_naddr.to_string();
                                let is_viewing_live = *viewing_live_revision.read();
                                let has_live_copy = live_update_event.read().is_some();

                                rsx! {
                                    div { class: "mb-5 rounded-2xl bg-card border border-border/70 p-4 space-y-3 text-sm",
                                        div { class: "flex items-center justify-between gap-3 flex-wrap",
                                            div { class: "flex items-center gap-2",
                                                span { class: "w-2 h-2 rounded-full bg-emerald-500 shrink-0" }
                                                span { class: "font-medium text-foreground",
                                                    "Lives natively on Nostr ({live_kind_label})"
                                                }
                                            }
                                            div { class: "flex items-center gap-2 flex-wrap",
                                                Link {
                                                    to: crate::route_paths::address(event_naddr),
                                                    class: "inline-flex items-center gap-1 px-3 py-1 rounded-full text-xs font-medium bg-primary text-primary-foreground hover:bg-primary/90 transition",
                                                    "Open Live Event"
                                                }
                                                button {
                                                    r#type: "button",
                                                    disabled: *checking_live.read(),
                                                    class: "inline-flex items-center gap-1.5 px-3 py-1 rounded-full text-xs font-medium bg-muted/70 text-foreground hover:bg-accent border border-border/60 disabled:opacity-50 transition cursor-pointer",
                                                    onclick: move |_| {
                                                        let addr = addr_for_check.clone();
                                                        let token = live_check_stale.bump();
                                                        checking_live.set(true);
                                                        live_check_status.set(None);
                                                        spawn(async move {
                                                            match nostr_client::fetch_live_spec_event_by_naddr(&addr).await {
                                                                Ok(Some(ev)) => {
                                                                    if !live_check_stale.is_stale(token) {
                                                                        let updated = format_event_date(ev.created_at.as_secs());
                                                                        live_update_event.set(Some(ev));
                                                                        viewing_live_revision.set(true);
                                                                        live_check_status.set(Some(format!(
                                                                            "Loaded live relay revision (updated {updated})."
                                                                        )));
                                                                    }
                                                                }
                                                                Ok(None) => {
                                                                    if !live_check_stale.is_stale(token) {
                                                                        live_check_status.set(Some(
                                                                            "No live copy responded on connected relays; showing bundled snapshot.".to_string()
                                                                        ));
                                                                    }
                                                                }
                                                                Err(e) => {
                                                                    if !live_check_stale.is_stale(token) {
                                                                        live_check_status.set(Some(format!("Relay check failed: {e}")));
                                                                    }
                                                                }
                                                            }
                                                            if !live_check_stale.is_stale(token) {
                                                                checking_live.set(false);
                                                            }
                                                        });
                                                    },
                                                    RefreshIcon { class: format!("w-3.5 h-3.5 {}", if *checking_live.read() { "animate-spin" } else { "" }) }
                                                    span {
                                                        if *checking_live.read() { "Checking relays…" } else { "Check Relays for Updates" }
                                                    }
                                                }
                                                a {
                                                    href: "{mirror_url}",
                                                    target: "_blank",
                                                    rel: "noopener noreferrer",
                                                    class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent transition",
                                                    span { "{mirror_label}" }
                                                    ExternalLinkIcon { class: "w-3 h-3".to_string() }
                                                }
                                            }
                                        }
                                        if let Some(ref status) = *live_check_status.read() {
                                            div { class: "flex items-center justify-between gap-2 text-xs text-muted-foreground pt-1 border-t border-border/50",
                                                span { "{status}" }
                                                if has_live_copy {
                                                    button {
                                                        r#type: "button",
                                                        class: "text-primary font-medium hover:underline cursor-pointer shrink-0",
                                                        onclick: move |_| {
                                                            let cur = *viewing_live_revision.peek();
                                                            viewing_live_revision.set(!cur);
                                                        },
                                                        if is_viewing_live { "Switch to bundled snapshot" } else { "View live relay revision" }
                                                    }
                                                }
                                            }
                                        }
                                        if spec.spec_type == SpecType::Nkbip {
                                            details { class: "text-xs text-muted-foreground pt-1 border-t border-border/50",
                                                summary { class: "cursor-pointer hover:text-foreground transition",
                                                    "Historical origin reference"
                                                }
                                                p { class: "mt-1.5 leading-relaxed",
                                                    "Early 2024 drafts were originally published at "
                                                    a {
                                                        href: "https://github.com/limina1/NKBIPs",
                                                        target: "_blank",
                                                        rel: "noopener noreferrer",
                                                        class: "text-primary hover:underline",
                                                        "github.com/limina1/NKBIPs"
                                                    }
                                                    " (archived draft; the live Nostr events above are canonical)."
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        // Spec document body (auto-detects AsciiDoc vs Markdown!)
                        if let Some(ref body) = active_body {
                            div { id: "{SPEC_BODY_EL_ID}", class: "mb-8",
                                match body_format {
                                    ContentFormat::AsciiDoc | ContentFormat::Djot => rsx! {
                                        AsciiDocContent {
                                            content: body.clone(),
                                            format: Some(body_format),
                                            spec_source: spec_source_type,
                                            container_id: Some(format!("{SPEC_BODY_EL_ID}-inner")),
                                            on_headings_ready: Some(on_headings_ready),
                                        }
                                    },
                                    ContentFormat::Markdown => rsx! {
                                        ArticleContent {
                                            content: body.clone(),
                                            spec_source: spec_source_type,
                                            container_id: Some(format!("{SPEC_BODY_EL_ID}-inner")),
                                            on_headings_ready: Some(on_headings_ready),
                                        }
                                    },
                                }
                            }
                        }

                        // Live custom NIP engagement bar + NIP-22 threaded discussion
                        if let Some(ev) = custom_event_opt.clone() {
                            CustomNipEngagementBar {
                                event: ev.clone(),
                                comment_count: *comment_count_sig.read(),
                                on_reply: move |_| {
                                    let cur = *show_comment_composer.peek();
                                    show_comment_composer.set(!cur);
                                },
                                on_zap: move |_| show_zap_modal.set(true),
                                on_share: move |_| show_share_modal.set(true),
                            }
                            if *show_comment_composer.read() && has_signer {
                                div { class: "mb-6",
                                    ReplyComposer {
                                        target: ev.clone(),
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
                                coordinate: ev
                                    .tags
                                    .identifier()
                                    .map(|d| Coordinate::new(ev.kind, ev.pubkey).identifier(d)),
                                root: ev,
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
                        } else if let Some(ref url) = upstream_url {
                            div { class: "mt-8 pt-6 border-t border-border/70 flex items-center justify-between gap-3 flex-wrap text-xs text-muted-foreground",
                                span { "Local archive bundled in nostr.blue for instant offline reading." }
                                a {
                                    href: "{url}",
                                    target: "_blank",
                                    rel: "noopener noreferrer",
                                    class: "inline-flex items-center gap-1 text-primary hover:underline font-medium",
                                    span { "View canonical source upstream" }
                                    ExternalLinkIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                            }
                        }
                    }

                    // Sticky `xl:` Table of Contents rail
                    if has_toc {
                        aside { class: "hidden xl:block sticky top-[72px] max-h-[calc(100dvh-96px)] overflow-y-auto scrollbar-minimal pl-4 border-l border-border/60",
                            p { class: "text-[11px] font-semibold uppercase tracking-wider text-muted-foreground mb-2.5",
                                "On this page"
                            }
                            ArticleTocList {
                                headings: headings_snapshot,
                                active_heading: active_heading.read().clone(),
                            }
                        }
                    }
                }
            }

            // Share modal (works for BOTH live custom NIPs and bundled registry specs!)
            if *show_share_modal.read() {
                {
                    let origin = crate::stores::ui::settings_store::get_canonical_external_origin();
                    let target = if let Some(ev) = custom_event_opt.as_ref() {
                        ShareTarget::event(ev, Some(format!("{origin}/{nip_id_for_share}")))
                    } else {
                        let page_url = if nip_id_for_share.starts_with("naddr") {
                            format!("{origin}/{nip_id_for_share}")
                        } else {
                            format!("{origin}/nips/{nip_id_for_share}")
                        };
                        ShareTarget::content(
                            share_title.clone(),
                            page_url,
                            ShareKind::Event("Protocol Spec"),
                            None,
                            None,
                        )
                    };
                    rsx! {
                        ShareModal {
                            target,
                            on_close: move |_| show_share_modal.set(false),
                        }
                    }
                }
            }

            // Zap modal for live custom NIPs
            if *show_zap_modal.read()
                && let Some(ev) = custom_event_opt.as_ref()
            {
                ZapModal {
                    recipient_pubkey: author_pubkey.clone(),
                    recipient_name: author_display.clone(),
                    lud16: author_lud16.clone(),
                    lud06: author_lud06.clone(),
                    event_id: Some(ev.id.to_hex()),
                    on_close: move |_| show_zap_modal.set(false),
                }
            }

            // Profile Trust Sheet for live custom NIPs
            if *show_trust_sheet.read() && !author_pubkey.is_empty() {
                ProfileTrustSheet {
                    open: show_trust_sheet,
                    pubkey_hex: author_pubkey.clone(),
                    display_name: author_display.clone(),
                    ore_stats: trust_ore_stats,
                }
            }
        }
    }
}
