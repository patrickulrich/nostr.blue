//! Citations Home & Detail Viewers — NKBIP-03 Citations (Regular Kinds 30–33)
//!
//! Features:
//! - 52px frosted sticky headers (`has_custom_mobile_header`) with zero raw emojis
//! - Strict `HAS_SIGNER` + `USER_RELAYS_APPLIED` gating
//! - Debounced search backed by `use_stale_guard()`
//! - Click-through from `CitationsHome` cards to `crate::route_paths::citation_detail(&(nevent))`
//! - Detail viewer with canonical `[[citation::end::nevent1…]]` copy button, ShareModal,
//!   author trust badge/sheet, `WotAuthorCue`, `NoteFollowReportBanner`, and full metadata.
use crate::components::citation::card::{
    CitationCard, CitationCardSkeleton, CitationTypeIcon,
};
use crate::components::citation::editor_modal::CitationEditorModal;
use crate::components::icons::{
    AlertTriangleIcon, ArrowLeftIcon, BookOpenIcon, CheckIcon, CopyIcon, ExternalLinkIcon,
    GlobeIcon, Link2Icon, PenSquareIcon, SearchIcon, ShareIcon, SparklesIcon, XIcon,
};
use crate::components::{
    ClientInitializing, NoteFollowReportBanner, ProfileTrustBadge, ProfileTrustSheet,
    PublishQueueIndicator, ShareModal, ShareTarget, UserAvatar, WotAuthorCue,
};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::stores::citation_store::{
    cache_citation, fetch_citations_by_author, fetch_recent_citations, filter_citations_in_group,
    get_cached_citation, parse_citation_event, search_citations, CachedCitation, CitationGroup,
    USER_CITATIONS,
};
use crate::stores::nostr_client::fetching::fetch_event_targeted;
use crate::stores::relay::USER_RELAYS_APPLIED;
use crate::stores::{auth_store, nostr_client, profiles};
use crate::utils::format::format_npub_short;
use crate::utils::is_valid_http_url;
use crate::utils::nips::nip19::parse_event_id;
use crate::utils::nkbip03::{Citation, CitationStyle, CitationType};
use crate::utils::time::format_relative_time_ex;
use dioxus::prelude::*;
use nostrblue_core::stores::ui::i18n::tr;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CitationsScope {
    Recent,
    Mine,
}

impl CitationsScope {
    const fn id(self) -> &'static str {
        match self {
            Self::Recent => "recent",
            Self::Mine => "mine",
        }
    }

    fn label(self) -> String {
        match self {
            Self::Recent => tr("kb.recent_citations"),
            Self::Mine => tr("kb.my_citations"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CitationsTab {
    All,
    Internal,
    External,
    Hardcopy,
    Prompt,
}

impl CitationsTab {
    const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Internal => "Nostr",
            Self::External => "Web",
            Self::Hardcopy => "Books",
            Self::Prompt => "AI",
        }
    }

    fn count(self, group: &CitationGroup) -> usize {
        match self {
            Self::All => group.total_count(),
            Self::Internal => group.internal.len(),
            Self::External => group.external.len(),
            Self::Hardcopy => group.hardcopy.len(),
            Self::Prompt => group.prompt.len(),
        }
    }

    fn citations(self, group: &CitationGroup) -> Vec<CachedCitation> {
        match self {
            Self::All => group.all(),
            Self::Internal => group.internal.clone(),
            Self::External => group.external.clone(),
            Self::Hardcopy => group.hardcopy.clone(),
            Self::Prompt => group.prompt.clone(),
        }
    }
}

/// Citations Library home page (`/citations`).
#[component]
pub fn CitationsHome() -> Element {
    let nav = use_navigator();
    let mut active_scope = use_signal(|| CitationsScope::Recent);
    let mut active_tab = use_signal(|| CitationsTab::All);
    let mut recent_citations = use_signal(CitationGroup::default);
    let mut search_query = use_signal(String::new);
    let mut search_results = use_signal(|| None::<Vec<CachedCitation>>);
    let mut is_searching = use_signal(|| false);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let mut show_editor_modal = use_signal(|| false);
    let load_guard = use_stale_guard();
    let search_guard = use_stale_guard();

    let has_signer = *nostr_client::HAS_SIGNER.read();
    let relays_ready = *USER_RELAYS_APPLIED.read();
    let client_init = *nostr_client::CLIENT_INITIALIZED.read();
    let current_scope = *active_scope.read();

    // Load recent public citations (kinds 30..=33) for everyone (including logged-out users),
    // and gate author-scoped "My Citations" strictly on `HAS_SIGNER` + `USER_RELAYS_APPLIED`.
    use_effect(use_reactive(
        (&current_scope, &has_signer, &relays_ready, &client_init),
        move |(scope, signer_ready, user_relays_ready, init)| {
            if !init {
                return;
            }
            if signer_ready && !user_relays_ready {
                return;
            }
            match scope {
                CitationsScope::Recent => {
                    let token = load_guard.bump();
                    loading.set(true);
                    error.set(None);
                    spawn(async move {
                        match fetch_recent_citations(120).await {
                            Ok(group) => {
                                if !load_guard.is_stale(token) {
                                    recent_citations.set(group);
                                    loading.set(false);
                                }
                            }
                            Err(e) => {
                                if !load_guard.is_stale(token) {
                                    error.set(Some(e));
                                    loading.set(false);
                                }
                            }
                        }
                    });
                }
                CitationsScope::Mine => {
                    if !signer_ready {
                        loading.set(false);
                        error.set(None);
                        return;
                    }
                    let Some(pk) = auth_store::get_pubkey() else {
                        loading.set(false);
                        return;
                    };
                    let token = load_guard.bump();
                    loading.set(true);
                    error.set(None);
                    spawn(async move {
                        match fetch_citations_by_author(&pk, 200).await {
                            Ok(_) => {
                                if !load_guard.is_stale(token) {
                                    loading.set(false);
                                }
                            }
                            Err(e) => {
                                if !load_guard.is_stale(token) {
                                    error.set(Some(e));
                                    loading.set(false);
                                }
                            }
                        }
                    });
                }
            }
        },
    ));

    // Debounced search with `use_stale_guard()` across both public and personal scopes.
    use_effect(move || {
        let q = search_query.read().clone();
        let scope = *active_scope.read();
        let trimmed = q.trim().to_string();
        if trimmed.is_empty() {
            search_results.set(None);
            is_searching.set(false);
            return;
        }
        let token = search_guard.bump();
        is_searching.set(true);
        spawn(async move {
            crate::platform::timer::sleep_ms(220).await;
            if search_guard.is_stale(token) {
                return;
            }
            match scope {
                CitationsScope::Recent => {
                    let group = recent_citations.peek().clone();
                    let hits = filter_citations_in_group(&group, &trimmed, 60);
                    if !search_guard.is_stale(token) {
                        search_results.set(Some(hits));
                        is_searching.set(false);
                    }
                }
                CitationsScope::Mine => {
                    let Some(pk) = auth_store::get_pubkey() else {
                        if !search_guard.is_stale(token) {
                            search_results.set(Some(Vec::new()));
                            is_searching.set(false);
                        }
                        return;
                    };
                    match search_citations(&trimmed, &pk, 60).await {
                        Ok(hits) => {
                            if !search_guard.is_stale(token) {
                                search_results.set(Some(hits));
                                is_searching.set(false);
                            }
                        }
                        Err(e) => {
                            log::warn!("Citation search failed: {e}");
                            if !search_guard.is_stale(token) {
                                is_searching.set(false);
                            }
                        }
                    }
                }
            }
        });
    });

    let citations_to_display = use_memo(move || {
        if let Some(ref hits) = *search_results.read() {
            hits.clone()
        } else {
            match *active_scope.read() {
                CitationsScope::Recent => {
                    let group = recent_citations.read();
                    active_tab.read().citations(&group)
                }
                CitationsScope::Mine => {
                    let group = USER_CITATIONS.read();
                    active_tab.read().citations(&group)
                }
            }
        }
    });

    if !client_init {
        return rsx! {
            div { class: "flex items-center justify-center min-h-[60vh]", ClientInitializing {} }
        };
    }

    let active_group = match current_scope {
        CitationsScope::Recent => recent_citations.read().clone(),
        CitationsScope::Mine => USER_CITATIONS.read().clone(),
    };

    rsx! {
        div { class: "min-h-dynamic-screen pb-mobile-shell sm:pb-safe-player",
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
                div { class: "h-[52px] px-3 sm:px-4 flex items-center gap-2 sm:gap-3",
                    MobileMenuAvatarTrigger {}
                    div { class: "flex items-center gap-2 shrink-0",
                        BookOpenIcon { class: "w-5 h-5 text-primary hidden sm:block".to_string() }
                        h1 { class: "nb-font-editorial text-lg font-bold tracking-tight text-foreground",
                            "Citations"
                        }
                    }

                    div { class: "relative flex-1 max-w-md",
                        SearchIcon { class: "absolute left-3 top-1/2 -translate-y-1/2 w-4 h-4 text-muted-foreground pointer-events-none".to_string() }
                        input {
                            r#type: "search",
                            class: "w-full h-9 pl-9 pr-8 rounded-full bg-muted/60 border border-border/60 text-sm text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                            placeholder: "Search citations by title, author, URL…",
                            value: "{search_query}",
                            oninput: move |e| search_query.set(e.value()),
                        }
                        if !search_query.read().is_empty() {
                            button {
                                r#type: "button",
                                aria_label: "Clear search",
                                class: "absolute right-2.5 top-1/2 -translate-y-1/2 p-0.5 rounded-full text-muted-foreground hover:text-foreground cursor-pointer",
                                onclick: move |_| {
                                    search_query.set(String::new());
                                    search_results.set(None);
                                },
                                XIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }
                    }

                    div { class: "flex items-center gap-1.5 shrink-0 ml-auto",
                        Link {
                            to: crate::route_paths::publications_home(),
                            class: "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent transition",
                            "Publications"
                        }
                        if has_signer {
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 transition cursor-pointer",
                                onclick: move |_| show_editor_modal.set(true),
                                PenSquareIcon { class: "w-3.5 h-3.5".to_string() }
                                span { class: "hidden sm:inline", "New Citation" }
                            }
                        }
                        div { class: "lg:hidden",
                            PublishQueueIndicator {}
                        }
                    }
                }

                // Scope pills (`Recent` | `My Citations`) + Kind underline tabs
                div { class: "px-3 sm:px-4 flex items-center gap-2 border-t border-border/50 overflow-x-auto scrollbar-hide",
                    div { class: "flex items-center gap-1 py-1.5 pr-2 border-r border-border/60 shrink-0",
                        for scope in [CitationsScope::Recent, CitationsScope::Mine] {
                            {
                                let selected = current_scope == scope;
                                rsx! {
                                    button {
                                        key: "scope-{scope.id()}",
                                        r#type: "button",
                                        class: if selected {
                                            "px-2.5 py-1 rounded-full text-xs font-semibold bg-primary text-primary-foreground whitespace-nowrap transition cursor-pointer"
                                        } else {
                                            "px-2.5 py-1 rounded-full text-xs font-medium bg-muted/60 text-muted-foreground hover:text-foreground hover:bg-accent whitespace-nowrap transition cursor-pointer"
                                        },
                                        onclick: move |_| {
                                            active_scope.set(scope);
                                            search_results.set(None);
                                        },
                                        "{scope.label()}"
                                    }
                                }
                            }
                        }
                    }
                    for tab in [
                        CitationsTab::All,
                        CitationsTab::Internal,
                        CitationsTab::External,
                        CitationsTab::Hardcopy,
                        CitationsTab::Prompt,
                    ] {
                        {
                            let is_active = *active_tab.read() == tab;
                            let count = tab.count(&active_group);
                            rsx! {
                                button {
                                    key: "{tab.label()}",
                                    r#type: "button",
                                    class: if is_active {
                                        "inline-flex items-center gap-1.5 px-3 py-2.5 text-xs sm:text-sm font-semibold text-foreground border-b-2 border-primary whitespace-nowrap shrink-0 cursor-pointer"
                                    } else {
                                        "inline-flex items-center gap-1.5 px-3 py-2.5 text-xs sm:text-sm font-medium text-muted-foreground hover:text-foreground border-b-2 border-transparent whitespace-nowrap shrink-0 transition cursor-pointer"
                                    },
                                    onclick: move |_| {
                                        active_tab.set(tab);
                                        search_query.set(String::new());
                                        search_results.set(None);
                                    },
                                    match tab {
                                        CitationsTab::All => rsx! { BookOpenIcon { class: "w-3.5 h-3.5".to_string() } },
                                        CitationsTab::Internal => rsx! { CitationTypeIcon { citation_type: CitationType::Internal, class: "w-3.5 h-3.5".to_string() } },
                                        CitationsTab::External => rsx! { CitationTypeIcon { citation_type: CitationType::ExternalWeb, class: "w-3.5 h-3.5".to_string() } },
                                        CitationsTab::Hardcopy => rsx! { CitationTypeIcon { citation_type: CitationType::Hardcopy, class: "w-3.5 h-3.5".to_string() } },
                                        CitationsTab::Prompt => rsx! { CitationTypeIcon { citation_type: CitationType::Prompt, class: "w-3.5 h-3.5".to_string() } },
                                    }
                                    span { "{tab.label()}" }
                                    if count > 0 {
                                        span { class: "px-1.5 py-0.5 text-[10px] rounded-full bg-muted text-muted-foreground tabular-nums",
                                            "{count}"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            main { class: "max-w-6xl mx-auto px-4 py-6",
                if current_scope == CitationsScope::Mine && !has_signer {
                    div { class: "flex flex-col items-center justify-center py-20 text-center space-y-4",
                        div { class: "nb-orb-surface w-14 h-14 rounded-2xl flex items-center justify-center text-primary",
                            BookOpenIcon { class: "w-7 h-7".to_string() }
                        }
                        div { class: "space-y-1 max-w-md",
                            h2 { class: "text-lg font-semibold text-foreground",
                                "Sign in to manage your NKBIP-03 citations"
                            }
                            p { class: "text-sm text-muted-foreground",
                                "Publish verifiable internal Nostr, web, hardcopy, and AI prompt citations (kinds 30–33), or switch to Recent to browse public citations."
                            }
                        }
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-2 px-4 py-2 rounded-full text-sm font-medium border border-border hover:bg-accent transition cursor-pointer",
                            onclick: move |_| active_scope.set(CitationsScope::Recent),
                            "Browse Recent Public Citations"
                        }
                    }
                } else if *loading.read() || *is_searching.read() {
                    div { class: "grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-4",
                        for i in 0..6 {
                            CitationCardSkeleton { key: "cit-skel-{i}" }
                        }
                    }
                } else if let Some(ref err) = *error.read() {
                    div { class: "flex flex-col items-center justify-center py-16 text-center space-y-3",
                        AlertTriangleIcon { class: "w-10 h-10 text-destructive".to_string() }
                        h2 { class: "text-lg font-semibold text-foreground", "Failed to load citations" }
                        p { class: "text-sm text-muted-foreground max-w-md", "{err}" }
                    }
                } else if citations_to_display.read().is_empty() {
                    div { class: "flex flex-col items-center justify-center py-16 text-center space-y-4",
                        div { class: "nb-orb-surface w-14 h-14 rounded-2xl flex items-center justify-center text-primary",
                            if !search_query.read().is_empty() {
                                SearchIcon { class: "w-7 h-7".to_string() }
                            } else {
                                BookOpenIcon { class: "w-7 h-7".to_string() }
                            }
                        }
                        div { class: "space-y-1 max-w-md",
                            h2 { class: "text-lg font-semibold text-foreground",
                                if !search_query.read().is_empty() {
                                    "No matching citations"
                                } else {
                                    "No citations yet"
                                }
                            }
                            p { class: "text-sm text-muted-foreground",
                                if !search_query.read().is_empty() {
                                    "Try another search query."
                                } else if current_scope == CitationsScope::Recent {
                                    "No recent public NKBIP-03 citations were found on connected relays."
                                } else {
                                    "Create your first NKBIP-03 citation to embed in wiki pages and publications."
                                }
                            }
                        }
                        if has_signer && search_query.read().is_empty() {
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-2 px-4 py-2 bg-primary text-primary-foreground rounded-full text-sm font-medium hover:bg-primary/90 transition cursor-pointer",
                                onclick: move |_| show_editor_modal.set(true),
                                PenSquareIcon { class: "w-4 h-4".to_string() }
                                "Create Citation"
                            }
                        }
                    }
                } else {
                    div { class: "grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-4",
                        for citation in citations_to_display.read().iter() {
                            CitationCard {
                                key: "{citation.event.id.to_hex()}",
                                citation: citation.clone(),
                                on_click: move |c: CachedCitation| {
                                    nav.push(crate::route_paths::citation_detail(&(c.identifier())));
                                },
                            }
                        }
                    }
                }
            }

            if has_signer {
                CitationEditorModal { show: show_editor_modal }
            }
        }
    }
}

/// Citation detail page (`/citations/:naddr` or `/<nevent>` for kinds 30–33).
#[component]
pub fn CitationViewer(naddr: String) -> Element {
    let nav = use_navigator();
    let toast = consume_toast();
    let mut citation = use_signal(|| None::<CachedCitation>);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let mut show_share = use_signal(|| false);
    let mut show_trust = use_signal(|| false);
    let mut copied_macro = use_signal(|| false);
    let trust_ore = use_signal(|| None);
    let request_id = use_stale_guard();

    let client_init = *nostr_client::CLIENT_INITIALIZED.read();
    use_effect(use_reactive(
        (&naddr, &client_init),
        move |(id, client_initialized)| {
            if !client_initialized {
                return;
            }
            let current_id = request_id.bump();
            loading.set(true);
            error.set(None);
            citation.set(None);
            spawn(async move {
                let Some(parsed) = parse_event_id(&id) else {
                    if !request_id.is_stale(current_id) {
                        error.set(Some("Invalid citation identifier (expected nevent or hex event ID)".to_string()));
                        loading.set(false);
                    }
                    return;
                };
                let event_id_hex = parsed.event_id.to_hex();

                if let Some(cached) = get_cached_citation(&event_id_hex) {
                    if !request_id.is_stale(current_id) {
                        citation.set(Some(cached));
                        loading.set(false);
                    }
                    return;
                }

                match fetch_event_targeted(parsed, Duration::from_secs(12)).await {
                    Ok(Some(event)) => {
                        let kind = event.kind.as_u16();
                        if !matches!(kind, 30..=33) {
                            if !request_id.is_stale(current_id) {
                                error.set(Some(format!("Not an NKBIP-03 citation (kind {kind})")));
                                loading.set(false);
                            }
                            return;
                        }
                        if let Some(c) = parse_citation_event(&event) {
                            cache_citation(c.clone());
                            if !request_id.is_stale(current_id) {
                                citation.set(Some(c));
                            }
                        } else if !request_id.is_stale(current_id) {
                            error.set(Some("Failed to parse citation event".to_string()));
                        }
                        if !request_id.is_stale(current_id) {
                            loading.set(false);
                        }
                    }
                    Ok(None) => {
                        if !request_id.is_stale(current_id) {
                            error.set(Some("Citation not found on connected relays".to_string()));
                            loading.set(false);
                        }
                    }
                    Err(e) => {
                        if !request_id.is_stale(current_id) {
                            error.set(Some(e));
                            loading.set(false);
                        }
                    }
                }
            });
        },
    ));

    if !client_init {
        return rsx! { ClientInitializing {} };
    }

    let loading_val = *loading.read();
    let error_val = error.read().clone();
    let citation_data = citation.read().clone();

    let author_hex = citation_data.as_ref().map(|c| c.event.pubkey.to_hex());
    if let Some(ref pk) = author_hex
        && profiles::get_profile_tracked(pk).is_none()
    {
        profiles::queue_profile_request(pk.clone());
    }
    let author_profile = author_hex.as_deref().and_then(profiles::get_profile_tracked);
    let author_name = author_profile
        .as_ref()
        .and_then(profiles::display_name_or_name)
        .or_else(|| author_hex.as_deref().map(format_npub_short))
        .unwrap_or_default();
    let author_picture = author_profile.as_ref().and_then(|p| p.picture.clone());
    let is_own = author_hex
        .as_deref()
        .is_some_and(|pk| auth_store::get_pubkey().as_deref() == Some(pk));

    rsx! {
        div { class: "min-h-dynamic-screen pb-mobile-shell sm:pb-safe-player",
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
                div { class: "h-[52px] px-3 sm:px-4 flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2 min-w-0",
                        button {
                            r#type: "button",
                            aria_label: "Back to Citations",
                            class: "p-2 -ml-1 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer shrink-0",
                            onclick: move |_| {
                                nav.push(crate::route_paths::citations_home());
                            },
                            ArrowLeftIcon { class: "w-5 h-5".to_string() }
                        }
                        h1 { class: "nb-font-editorial text-sm sm:text-base font-bold truncate",
                            {
                                citation_data
                                    .as_ref()
                                    .map(|c| {
                                        let t = c.citation.base().title.trim();
                                        if t.is_empty() { "Citation".to_string() } else { t.to_string() }
                                    })
                                    .unwrap_or_else(|| "Citation".to_string())
                            }
                        }
                    }
                    if let Some(ref c) = citation_data {
                        {
                            let macro_str = CitationStyle::End.format_markup(&c.identifier());
                            rsx! {
                                div { class: "flex items-center gap-1.5 shrink-0",
                                    button {
                                        r#type: "button",
                                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium border border-border/70 hover:bg-accent transition cursor-pointer",
                                        onclick: move |_| {
                                            let m = macro_str.clone();
                                            spawn(async move {
                                                if crate::platform::clipboard::copy_to_clipboard(&m).await.is_ok() {
                                                    copied_macro.set(true);
                                                    toast.success(
                                                        "Copied citation markup".to_string(),
                                                        ToastOptions::new().duration(Duration::from_secs(2)),
                                                    );
                                                    crate::platform::timer::sleep_ms(1800).await;
                                                    copied_macro.set(false);
                                                }
                                            });
                                        },
                                        if *copied_macro.read() {
                                            CheckIcon { class: "w-3.5 h-3.5 text-emerald-500".to_string() }
                                            span { "Copied" }
                                        } else {
                                            CopyIcon { class: "w-3.5 h-3.5".to_string() }
                                            span { class: "hidden sm:inline", "Copy Macro" }
                                        }
                                    }
                                    button {
                                        r#type: "button",
                                        aria_label: "Share citation",
                                        class: "p-2 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                                        onclick: move |_| show_share.set(true),
                                        ShareIcon { class: "w-4 h-4".to_string() }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            div { class: "max-w-3xl mx-auto px-4 py-6",
                if loading_val {
                    CitationCardSkeleton {}
                } else if let Some(ref err) = error_val {
                    div { class: "rounded-2xl border border-destructive/25 bg-destructive/10 p-6 text-center space-y-2",
                        AlertTriangleIcon { class: "w-8 h-8 text-destructive mx-auto".to_string() }
                        p { class: "text-sm text-destructive", "{err}" }
                    }
                } else if let Some(ref c) = citation_data {
                    div { class: "space-y-5",
                        NoteFollowReportBanner { event_id: c.event.id.to_hex() }

                        // Author trust card
                        if let Some(ref pk) = author_hex {
                            div { class: "rounded-2xl bg-card border border-border/60 p-4 flex items-center justify-between gap-3 flex-wrap",
                                div { class: "flex items-center gap-2.5 min-w-0",
                                    Link {
                                        to: crate::route_paths::profile(&(crate::utils::nips::nip19_urls::profile_route_id(pk))),
                                        class: "inline-flex items-center gap-2.5 hover:opacity-85 transition",
                                        UserAvatar {
                                            picture: author_picture.clone(),
                                            name: author_name.clone(),
                                            class: "w-9 h-9 rounded-full".to_string(),
                                            author_pubkey: Some(pk.clone()),
                                        }
                                        div { class: "min-w-0",
                                            p { class: "text-sm font-semibold text-foreground truncate", "{author_name}" }
                                            p { class: "text-xs text-muted-foreground",
                                                "Kind {c.citation.kind()} · {format_relative_time_ex(c.event.created_at, true, true)}"
                                            }
                                        }
                                    }
                                    WotAuthorCue { author_pubkey: pk.clone() }
                                    ProfileTrustBadge {
                                        pubkey_hex: pk.clone(),
                                        is_own_profile: is_own,
                                        on_open_sheet: move |_| show_trust.set(true),
                                    }
                                }
                                span { class: "text-[11px] font-mono text-muted-foreground truncate max-w-[200px]",
                                    "{c.identifier()}"
                                }
                            }
                        }

                        CitationCard { citation: c.clone() }

                        // Source details block
                        div { class: "rounded-2xl bg-card border border-border/60 p-5 space-y-3",
                            h2 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                                "Source Details"
                            }
                            match &c.citation {
                                Citation::Internal(i) => rsx! {
                                    div { class: "flex items-center gap-2 text-sm",
                                        Link2Icon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                                        span { class: "font-mono text-xs break-all", "{i.coordinate}" }
                                    }
                                },
                                Citation::ExternalWeb(w) => rsx! {
                                    div { class: "flex items-center gap-2 text-sm",
                                        GlobeIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                                        if is_valid_http_url(&w.url) {
                                            a {
                                                href: "{w.url}",
                                                target: "_blank",
                                                rel: "noopener noreferrer",
                                                class: "text-primary hover:underline break-all inline-flex items-center gap-1",
                                                span { "{w.url}" }
                                                ExternalLinkIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                            }
                                        } else {
                                            span { class: "break-all text-muted-foreground", "{w.url}" }
                                        }
                                    }
                                },
                                Citation::Hardcopy(h) => rsx! {
                                    div { class: "space-y-1.5 text-sm",
                                        if let Some(ref pub_by) = h.published_by {
                                            p { span { class: "text-muted-foreground", "Publisher: " } "{pub_by}" }
                                        }
                                        if let Some(ref pages) = h.page_range {
                                            p { span { class: "text-muted-foreground", "Pages: " } "{pages}" }
                                        }
                                        if let Some(ref doi) = h.doi {
                                            p { span { class: "text-muted-foreground", "DOI: " } code { class: "font-mono text-xs", "{doi}" } }
                                        }
                                    }
                                },
                                Citation::Prompt(p) => rsx! {
                                    div { class: "space-y-1.5 text-sm",
                                        div { class: "flex items-center gap-2",
                                            SparklesIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                                            span { class: "font-medium", "{p.llm}" }
                                            if let Some(ref ver) = p.version {
                                                span { class: "px-2 py-0.5 rounded-full text-xs font-mono bg-muted text-muted-foreground", "{ver}" }
                                            }
                                        }
                                        if let Some(ref sum) = p.base.summary {
                                            p { class: "text-muted-foreground text-xs leading-relaxed", "{sum}" }
                                        }
                                    }
                                },
                            }
                        }

                        // Full cited text
                        {
                            let full_content = c.citation.base().content.clone();
                            rsx! {
                                div { class: "rounded-2xl bg-card border border-border/60 p-5 space-y-2.5",
                                    h2 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                                        "Cited Passage"
                                    }
                                    if full_content.is_empty() {
                                        p { class: "text-sm text-muted-foreground italic", "No cited passage text." }
                                    } else {
                                        blockquote { class: "border-l-2 border-primary/50 pl-4 text-sm sm:text-base leading-relaxed whitespace-pre-wrap text-foreground/95",
                                            "{full_content}"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if *show_share.read()
                && let Some(ref c) = citation_data
            {
                ShareModal {
                    target: ShareTarget::event(&c.event, None),
                    on_close: move |_| show_share.set(false),
                }
            }

            if let Some(pk) = author_hex {
                ProfileTrustSheet {
                    open: show_trust,
                    pubkey_hex: pk,
                    display_name: author_name,
                    ore_stats: trust_ore,
                }
            }
        }
    }
}
