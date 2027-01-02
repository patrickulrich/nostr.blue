//! Global `Cmd/Ctrl+K` Command Palette mounted inside [`crate::routes::Layout`].
//!
//! Strictly `wasm-split` isolated: imports ZERO vertical crate modules and
//! navigates exclusively via root [`Route`] values backed by [`SidebarItem`]
//! and [`crate::routes::settings::catalog`] metadata.

use dioxus::prelude::*;
use dioxus::router::Navigator;
use nostrblue_protocol::CompactSortExt;
use nostrblue_ui::{Modal, ModalAnchor, ModalSize};

use crate::components::icons::{
    CompassIcon, GlobeIcon, LockIcon, MoonIcon, PenSquareIcon, SearchIcon, SettingsIcon, SunIcon,
    XIcon,
};
use crate::routes::settings::catalog::build_settings_catalog;
use crate::routes::sidebar_icons::render_sidebar_icon;
use crate::routes::Route;
use crate::stores::auth_store;
use crate::stores::privacy_lock::{self, LockScope};
use crate::stores::sidebar_store::SidebarItem;
use crate::stores::theme_store::{self, Theme};

/// Grouping category displayed in the command palette result list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandGroup {
    QuickActions,
    Navigation,
    Settings,
}

fn tr_safe(key: &str) -> String {
    if dioxus::core::Runtime::try_current().is_some() {
        crate::stores::ui::i18n::tr(key)
    } else {
        crate::stores::ui::i18n::tr_with_locale(key, crate::stores::ui::i18n::Locale::En)
    }
}

impl CommandGroup {
    pub fn label(self) -> String {
        match self {
            Self::QuickActions => tr_safe("command.group_actions"),
            Self::Navigation => tr_safe("command.group_navigation"),
            Self::Settings => tr_safe("command.group_settings"),
        }
    }
}

/// Visual icon discriminator for a palette entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandIcon {
    Sidebar(SidebarItem),
    Settings,
    NewPost,
    ThemeToLight,
    ThemeToDark,
    Lock,
    Search,
    Explore,
    Relays,
}

/// Action executed when the user activates a palette entry.
#[derive(Clone, Debug, PartialEq)]
pub enum CommandAction {
    Navigate(Route),
    ToggleTheme,
    LockApp,
}

/// One searchable entry in the `Cmd/Ctrl+K` Command Palette.
#[derive(Clone, Debug, PartialEq)]
pub struct CommandEntry {
    pub id: String,
    pub group: CommandGroup,
    pub title: String,
    pub subtitle: String,
    pub keywords: Vec<String>,
    pub icon: CommandIcon,
    pub action: CommandAction,
}

/// Snapshot of shell state used to build the command palette catalog.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PaletteContext {
    pub is_authenticated: bool,
    pub pubkey: Option<String>,
    pub is_dark_mode: bool,
    pub privacy_lock_configured: bool,
}

/// Pure Privacy Lock gating decision for toggling the command palette.
///
/// When `LockScope::App` is locked, the palette is forced closed and can never
/// open via shortcut or click.
pub const fn next_palette_open_state(currently_open: bool, app_locked: bool) -> bool {
    if app_locked {
        false
    } else {
        !currently_open
    }
}

/// Synchronous check for whether the command palette is currently permitted to open.
pub fn can_open_command_palette() -> bool {
    !privacy_lock::is_scope_locked_sync(LockScope::App)
}

/// Wrap-around keyboard index navigation helper for `ArrowDown` (`+1`) and
/// `ArrowUp` (`-1`).
pub fn step_selected_index(current: usize, len: usize, delta: isize) -> usize {
    if len == 0 {
        return 0;
    }
    let normalized = (current % len) as isize;
    (normalized + delta).rem_euclid(len as isize) as usize
}

fn sidebar_item_extra_keywords(item: SidebarItem) -> &'static [&'static str] {
    match item {
        SidebarItem::Home => &["feed", "timeline", "following", "notes"],
        SidebarItem::Explore => &["discover", "global", "feeds", "browse"],
        SidebarItem::Messages => &["dms", "direct messages", "inbox", "nip-17", "chat"],
        SidebarItem::Marmot => &["mls", "encrypted groups", "private groups"],
        SidebarItem::Notifications => &["alerts", "mentions", "replies", "zaps"],
        SidebarItem::Profile => &["me", "my profile", "account", "npub"],
        SidebarItem::Settings => &["preferences", "config", "options"],
        SidebarItem::Articles => &["blog", "long-form", "read", "nip-23"],
        SidebarItem::Live => &["livestreams", "stream", "nip-53"],
        SidebarItem::Verts => &["shorts", "reels", "vertical video"],
        SidebarItem::Shop => &["marketplace", "store", "buy", "sell", "nip-99"],
        SidebarItem::Code => &["git", "repos", "repositories", "nip-34"],
        SidebarItem::Sites => &["nsite", "nsites", "napplets", "nip-5a"],
        SidebarItem::Blossom => &["media", "uploads", "storage", "files"],
        SidebarItem::AIChat => &["ai", "llm", "assistant", "chat"],
        SidebarItem::Mostro => &["p2p", "exchange", "trade", "escrow"],
        SidebarItem::WalletHub => &["wallet", "balance", "send", "receive", "payments"],
        SidebarItem::Calendar => &["schedule", "reminders", "ics"],
        SidebarItem::Maps => &["map", "locations", "places"],
        SidebarItem::Games => &["arcade", "chess", "play"],
        SidebarItem::Wiki => &["knowledge", "nip-54", "docs"],
        SidebarItem::Publications => &["books", "kb", "reading"],
        _ => &[],
    }
}

fn sidebar_item_label_safe(item: SidebarItem) -> String {
    if dioxus::core::Runtime::try_current().is_some() {
        let lbl = item.label();
        if !lbl.is_empty() {
            return lbl;
        }
    }
    item.id()
        .split('_')
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Build the full ordered command palette catalog from Quick Actions,
/// compile-enabled visible [`SidebarItem`]s, and [`build_settings_catalog`].
pub fn build_command_entries(ctx: &PaletteContext) -> Vec<CommandEntry> {
    let mut entries = Vec::with_capacity(96);

    // 1. Quick Actions
    if ctx.is_authenticated {
        entries.push(CommandEntry {
            id: "action-new-post".to_string(),
            group: CommandGroup::QuickActions,
            title: tr_safe("social.new_post"),
            subtitle: "Compose and publish a new Nostr note".to_string(),
            keywords: vec![
                "compose".into(),
                "write".into(),
                "note".into(),
                "post".into(),
                "publish".into(),
                "create".into(),
            ],
            icon: CommandIcon::NewPost,
            action: CommandAction::Navigate(Route::NoteNew { quote: None }),
        });
    }

    entries.push(CommandEntry {
        id: "action-toggle-theme".to_string(),
        group: CommandGroup::QuickActions,
        title: if ctx.is_dark_mode {
            "Switch to Light Theme".to_string()
        } else {
            "Switch to Dark Theme".to_string()
        },
        subtitle: "Toggle between light and dark color modes".to_string(),
        keywords: vec![
            "theme".into(),
            "dark".into(),
            "light".into(),
            "mode".into(),
            "appearance".into(),
            "color".into(),
            "toggle".into(),
        ],
        icon: if ctx.is_dark_mode {
            CommandIcon::ThemeToLight
        } else {
            CommandIcon::ThemeToDark
        },
        action: CommandAction::ToggleTheme,
    });

    if ctx.privacy_lock_configured {
        entries.push(CommandEntry {
            id: "action-lock-app".to_string(),
            group: CommandGroup::QuickActions,
            title: "Lock App".to_string(),
            subtitle: "Immediately engage Privacy Lock across configured scopes".to_string(),
            keywords: vec![
                "lock".into(),
                "privacy".into(),
                "pin".into(),
                "passphrase".into(),
                "security".into(),
            ],
            icon: CommandIcon::Lock,
            action: CommandAction::LockApp,
        });
    }

    entries.push(CommandEntry {
        id: "action-search-nostr".to_string(),
        group: CommandGroup::QuickActions,
        title: "Search Nostr".to_string(),
        subtitle: "Search posts, profiles, hashtags, and NIP-19 identifiers".to_string(),
        keywords: vec![
            "search".into(),
            "find".into(),
            "lookup".into(),
            "people".into(),
            "notes".into(),
            "hashtags".into(),
        ],
        icon: CommandIcon::Search,
        action: CommandAction::Navigate(Route::Search { q: String::new() }),
    });

    entries.push(CommandEntry {
        id: "action-explore".to_string(),
        group: CommandGroup::QuickActions,
        title: tr_safe("nav.explore"),
        subtitle: "Discover global feeds, trending topics, and custom DVMs".to_string(),
        keywords: vec![
            "explore".into(),
            "discover".into(),
            "global".into(),
            "feeds".into(),
            "browse".into(),
        ],
        icon: CommandIcon::Explore,
        action: CommandAction::Navigate(Route::Explore { dvm: None }),
    });

    entries.push(CommandEntry {
        id: "action-relays".to_string(),
        group: CommandGroup::QuickActions,
        title: tr_safe("settings.relays"),
        subtitle: "Manage NIP-65 outbox/inbox relays, DM relays, and live pool".to_string(),
        keywords: vec![
            "relays".into(),
            "nip-65".into(),
            "outbox".into(),
            "inbox".into(),
            "wss".into(),
            "connections".into(),
        ],
        icon: CommandIcon::Relays,
        action: CommandAction::Navigate(Route::SettingsRelays {}),
    });

    // 2. Enabled/visible SidebarItem destinations
    for item in SidebarItem::iter() {
        if item.is_hidden() || item == SidebarItem::Explore {
            continue;
        }
        if item.requires_auth() && !ctx.is_authenticated {
            continue;
        }
        let Some(route) = item.as_route(ctx.pubkey.as_deref()) else {
            continue;
        };
        let label = sidebar_item_label_safe(item);
        let subtitle = item
            .directory_group()
            .map(|g| g.title().to_string())
            .unwrap_or_else(|| "Core Navigation".to_string());
        let mut keywords = vec![item.id().replace('_', " "), subtitle.to_ascii_lowercase()];
        for &extra in sidebar_item_extra_keywords(item) {
            keywords.push(extra.to_string());
        }
        entries.push(CommandEntry {
            id: format!("nav-{}", item.id()),
            group: CommandGroup::Navigation,
            title: label,
            subtitle,
            keywords,
            icon: CommandIcon::Sidebar(item),
            action: CommandAction::Navigate(route),
        });
    }

    // 3. Settings pages & sections from the shared catalog
    for item in build_settings_catalog() {
        if item.requires_auth && !ctx.is_authenticated {
            continue;
        }
        let mut keywords: Vec<String> = item.keywords.iter().map(|s| (*s).to_string()).collect();
        keywords.push("settings".to_string());
        keywords.push(item.category.short_title().to_ascii_lowercase());
        entries.push(CommandEntry {
            id: format!("settings-{}", item.id),
            group: CommandGroup::Settings,
            title: item.title.to_string(),
            subtitle: format!("{} · {}", item.category.short_title(), item.subtitle),
            keywords,
            icon: CommandIcon::Settings,
            action: CommandAction::Navigate(item.route),
        });
    }

    entries
}

/// Ordered-character subsequence fuzzy match returning a higher score for
/// tighter, more consecutive matches.
fn subsequence_score(needle: &str, haystack: &str) -> Option<u32> {
    let mut needle_chars = needle.chars();
    let mut current = needle_chars.next()?;
    let mut matched = 0u32;
    let mut consecutive = 0u32;
    let mut best_run = 0u32;
    let mut first_pos: Option<usize> = None;
    let mut last_pos = 0usize;

    for (pos, ch) in haystack.chars().enumerate() {
        if ch == current {
            first_pos.get_or_insert(pos);
            if matched > 0 && pos == last_pos + 1 {
                consecutive += 1;
            } else {
                consecutive = 1;
            }
            best_run = best_run.max(consecutive);
            last_pos = pos;
            matched += 1;
            match needle_chars.next() {
                Some(next) => current = next,
                None => {
                    let span = last_pos.saturating_sub(first_pos.unwrap_or(0)) as u32;
                    let compactness = 40u32.saturating_sub(span);
                    return Some(60 + (best_run * 12).min(60) + compactness);
                }
            }
        }
    }
    None
}

fn score_token_against_text(token: &str, text_lower: &str, allow_fuzzy: bool) -> Option<u32> {
    if text_lower == token {
        return Some(1000);
    }
    if text_lower.starts_with(token) {
        return Some(650);
    }
    if text_lower
        .split(|c: char| !c.is_alphanumeric())
        .any(|word| !word.is_empty() && word.starts_with(token))
    {
        return Some(480);
    }
    if text_lower.contains(token) {
        return Some(320);
    }
    if allow_fuzzy && token.len() >= 2 {
        return subsequence_score(token, text_lower);
    }
    None
}

/// Filter and rank command palette entries against `query` using multi-token
/// prefix, substring, and subsequence fuzzy matching.
pub fn filter_command_entries(entries: &[CommandEntry], query: &str) -> Vec<CommandEntry> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return entries.to_vec();
    }
    let tokens: Vec<String> = trimmed
        .split_whitespace()
        .map(str::to_ascii_lowercase)
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.is_empty() {
        return entries.to_vec();
    }

    let mut scored: Vec<(u32, usize, CommandEntry)> = Vec::new();
    for (idx, entry) in entries.iter().enumerate() {
        let title_lower = entry.title.to_ascii_lowercase();
        let subtitle_lower = entry.subtitle.to_ascii_lowercase();
        let group_lower = entry.group.label().to_ascii_lowercase();

        let mut total_score = 0u32;
        let mut all_matched = true;

        for token in &tokens {
            let mut best_token_score: Option<u32> = None;

            if let Some(s) = score_token_against_text(token, &title_lower, true) {
                best_token_score = Some(best_token_score.map_or(s + 200, |prev| prev.max(s + 200)));
            }
            for kw in &entry.keywords {
                let kw_lower = kw.to_ascii_lowercase();
                if let Some(s) = score_token_against_text(token, &kw_lower, token.len() >= 3) {
                    let weighted = s / 2 + 80;
                    best_token_score =
                        Some(best_token_score.map_or(weighted, |prev| prev.max(weighted)));
                }
            }
            if let Some(s) = score_token_against_text(token, &subtitle_lower, false) {
                let weighted = s / 3 + 30;
                best_token_score =
                    Some(best_token_score.map_or(weighted, |prev| prev.max(weighted)));
            }
            if group_lower.starts_with(token) {
                best_token_score = Some(best_token_score.map_or(110, |prev| prev.max(110)));
            }

            match best_token_score {
                Some(s) => total_score = total_score.saturating_add(s),
                None => {
                    all_matched = false;
                    break;
                }
            }
        }

        if all_matched {
            scored.push((total_score, idx, entry.clone()));
        }
    }

    scored.sort_compact_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let mut results: Vec<CommandEntry> = scored.into_iter().map(|(_, _, e)| e).collect();

    // Always append a direct Nostr Search fallback for arbitrary queries so
    // `Cmd/Ctrl+K` can jump straight into `/search?q=...` as well.
    results.push(CommandEntry {
        id: "action-search-query".to_string(),
        group: CommandGroup::QuickActions,
        title: format!("Search Nostr for \"{trimmed}\""),
        subtitle: "Run a full search across posts, profiles, and tags".to_string(),
        keywords: Vec::new(),
        icon: CommandIcon::Search,
        action: CommandAction::Navigate(Route::Search {
            q: trimmed.to_string(),
        }),
    });

    results
}

fn render_entry_icon(icon: CommandIcon) -> Element {
    match icon {
        CommandIcon::Sidebar(item) => render_sidebar_icon(&item, "w-4 h-4"),
        CommandIcon::Settings => rsx! { SettingsIcon { class: "w-4 h-4".to_string() } },
        CommandIcon::NewPost => rsx! { PenSquareIcon { class: "w-4 h-4".to_string() } },
        CommandIcon::ThemeToLight => rsx! { SunIcon { class: "w-4 h-4".to_string() } },
        CommandIcon::ThemeToDark => rsx! { MoonIcon { class: "w-4 h-4".to_string() } },
        CommandIcon::Lock => rsx! { LockIcon { class: "w-4 h-4".to_string() } },
        CommandIcon::Search => rsx! { SearchIcon { class: "w-4 h-4".to_string() } },
        CommandIcon::Explore => rsx! { CompassIcon { class: "w-4 h-4".to_string() } },
        CommandIcon::Relays => rsx! { GlobeIcon { class: "w-4 h-4".to_string() } },
    }
}

fn execute_command_entry(
    entry: &CommandEntry,
    navigator: Navigator,
    is_dark: bool,
    mut open: Signal<bool>,
) {
    open.set(false);
    match &entry.action {
        CommandAction::Navigate(route) => {
            navigator.push(route.clone());
        }
        CommandAction::ToggleTheme => {
            let next = if is_dark { Theme::Light } else { Theme::Dark };
            theme_store::set_theme(next);
        }
        CommandAction::LockApp => {
            privacy_lock::lock_all_scopes();
        }
    }
}

/// Shell-level `Cmd/Ctrl+K` Command Palette dialog.
#[component]
pub fn CommandPalette(mut open: Signal<bool>) -> Element {
    let navigator = use_navigator();
    let mut query = use_signal(String::new);
    let mut selected_index = use_signal(|| 0usize);

    let is_open = *open.read();
    let app_locked = privacy_lock::is_scope_locked_tracked(LockScope::App);

    use_effect(use_reactive(
        (&is_open, &app_locked),
        move |(currently_open, locked)| {
            if locked {
                let was_open = *open.peek();
                if was_open {
                    open.set(false);
                }
                return;
            }
            query.set(String::new());
            selected_index.set(0);
            if currently_open {
                let _ = document::eval(
                    r#"requestAnimationFrame(() => {
                        const el = document.getElementById('nb-command-palette-input');
                        if (el) { el.focus(); el.select(); }
                    });"#,
                );
            }
        },
    ));

    let active_sel = *selected_index.read();
    use_effect(use_reactive(
        (&is_open, &active_sel),
        move |(currently_open, _sel)| {
            if currently_open {
                let _ = document::eval(
                    r#"requestAnimationFrame(() => {
                        const el = document.querySelector('[data-cmd-active="true"]');
                        if (el && typeof el.scrollIntoView === 'function') {
                            el.scrollIntoView({ block: 'nearest' });
                        }
                    });"#,
                );
            }
        },
    ));

    if !is_open || app_locked {
        return rsx! {};
    }

    let auth = auth_store::AUTH_STATE.read().clone();
    let is_dark = theme_store::is_dark_mode();
    let privacy_cfg = privacy_lock::PRIVACY_LOCK_CONFIG.read().clone();
    let privacy_lock_configured = privacy_cfg.enabled
        && privacy_cfg.has_any_scope_enabled()
        && privacy_lock::has_credential();

    let ctx = PaletteContext {
        is_authenticated: auth.is_authenticated,
        pubkey: auth.pubkey,
        is_dark_mode: is_dark,
        privacy_lock_configured,
    };
    let all_entries = build_command_entries(&ctx);
    let current_query = query.read().clone();
    let filtered = filter_command_entries(&all_entries, &current_query);
    let total = filtered.len();
    let clamped_selected = if total == 0 {
        0
    } else {
        active_sel.min(total - 1)
    };
    let filtered_for_keys = filtered.clone();

    rsx! {
        crate::components::PrivacyLockGate {
            scope: LockScope::App,
            label: Some("nostr.blue".to_string()),
            Modal {
                open: true,
                on_close: move |_| open.set(false),
                label: Some("Command Palette".to_string()),
                size: Some(ModalSize::Lg),
                anchor: ModalAnchor::Top,
                class: Some("p-0 overflow-hidden rounded-2xl".to_string()),
                div {
                    class: "flex flex-col bg-card text-card-foreground",
                    "data-testid": "command-palette-dialog",
                    // Search header
                    div { class: "flex items-center gap-2.5 px-4 py-3 border-b border-border",
                        SearchIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                        input {
                            id: "nb-command-palette-input",
                            "data-testid": "command-palette-input",
                            r#type: "text",
                            role: "combobox",
                            aria_label: "{crate::stores::ui::i18n::tr(\"common.search\")}",
                            aria_expanded: "true",
                            aria_autocomplete: "list",
                            aria_controls: "nb-command-palette-list",
                            autofocus: true,
                            placeholder: "{crate::stores::ui::i18n::tr(\"command.placeholder\")}",
                            value: "{current_query}",
                            class: "flex-1 min-w-0 bg-transparent text-sm text-foreground placeholder:text-muted-foreground focus:outline-none",
                            oninput: move |evt| {
                                query.set(evt.value());
                                selected_index.set(0);
                            },
                            onkeydown: move |evt: KeyboardEvent| {
                                let count = filtered_for_keys.len();
                                match evt.key() {
                                    Key::ArrowDown => {
                                        evt.prevent_default();
                                        let cur = *selected_index.peek();
                                        selected_index.set(step_selected_index(cur, count, 1));
                                    }
                                    Key::ArrowUp => {
                                        evt.prevent_default();
                                        let cur = *selected_index.peek();
                                        selected_index.set(step_selected_index(cur, count, -1));
                                    }
                                    Key::Enter => {
                                        evt.prevent_default();
                                        if count > 0 {
                                            let idx = (*selected_index.peek()).min(count - 1);
                                            if let Some(entry) = filtered_for_keys.get(idx) {
                                                execute_command_entry(entry, navigator, is_dark, open);
                                            }
                                        }
                                    }
                                    Key::Escape => {
                                        evt.prevent_default();
                                        evt.stop_propagation();
                                        open.set(false);
                                    }
                                    _ => {}
                                }
                            },
                        }
                        if !current_query.is_empty() {
                            button {
                                r#type: "button",
                                aria_label: "Clear query",
                                class: "p-1 rounded-md text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                onclick: move |_| {
                                    query.set(String::new());
                                    selected_index.set(0);
                                },
                                XIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }
                        kbd { class: "hidden sm:inline-flex items-center px-1.5 py-0.5 rounded border border-border bg-muted text-[10px] font-mono text-muted-foreground shrink-0",
                            "ESC"
                        }
                    }

                    // Results list
                    div {
                        id: "nb-command-palette-list",
                        role: "listbox",
                        aria_label: "Command results",
                        class: "max-h-[60vh] overflow-y-auto scrollbar-styled py-2 px-2 space-y-0.5",
                        if filtered.is_empty() {
                            div { class: "px-4 py-8 text-center text-sm text-muted-foreground",
                                "{crate::stores::ui::i18n::tr(\"command.no_results\")}"
                            }
                        } else {
                            for (idx, entry) in filtered.iter().enumerate() {
                                {
                                    let show_group_header = idx == 0
                                        || filtered[idx - 1].group != entry.group;
                                    let is_active = idx == clamped_selected;
                                    let entry_for_click = entry.clone();
                                    rsx! {
                                        div { key: "{entry.id}",
                                            if show_group_header {
                                                div { class: "px-2.5 pt-2 pb-1 text-[11px] font-semibold uppercase tracking-wider text-muted-foreground",
                                                    "{entry.group.label()}"
                                                }
                                            }
                                            button {
                                                r#type: "button",
                                                role: "option",
                                                aria_selected: is_active,
                                                "data-cmd-active": if is_active { "true" } else { "false" },
                                                class: if is_active {
                                                    "w-full flex items-center gap-3 px-2.5 py-2 rounded-xl bg-accent text-foreground text-left transition cursor-pointer"
                                                } else {
                                                    "w-full flex items-center gap-3 px-2.5 py-2 rounded-xl text-foreground/90 hover:bg-accent/60 text-left transition cursor-pointer"
                                                },
                                                onmouseenter: move |_| selected_index.set(idx),
                                                onclick: move |_| {
                                                    execute_command_entry(
                                                        &entry_for_click,
                                                        navigator,
                                                        is_dark,
                                                        open,
                                                    );
                                                },
                                                span {
                                                    class: if is_active {
                                                        "w-8 h-8 rounded-lg bg-primary/15 text-primary flex items-center justify-center shrink-0"
                                                    } else {
                                                        "w-8 h-8 rounded-lg bg-muted text-muted-foreground flex items-center justify-center shrink-0"
                                                    },
                                                    {render_entry_icon(entry.icon)}
                                                }
                                                div { class: "min-w-0 flex-1",
                                                    div { class: "text-sm font-medium truncate", "{entry.title}" }
                                                    div { class: "text-xs text-muted-foreground truncate", "{entry.subtitle}" }
                                                }
                                                if is_active {
                                                    kbd { class: "hidden sm:inline-flex items-center px-1.5 py-0.5 rounded border border-border bg-background text-[10px] font-mono text-muted-foreground shrink-0",
                                                        "↵"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Footer keyboard hints
                    div { class: "px-4 py-2 border-t border-border bg-muted/30 flex items-center justify-between gap-2 text-[11px] text-muted-foreground",
                        div { class: "flex items-center gap-3",
                            span { class: "inline-flex items-center gap-1",
                                kbd { class: "px-1 py-0.5 rounded border border-border bg-background font-mono text-[10px]", "↑↓" }
                                "Navigate"
                            }
                            span { class: "inline-flex items-center gap-1",
                                kbd { class: "px-1 py-0.5 rounded border border-border bg-background font-mono text-[10px]", "↵" }
                                "Open"
                            }
                            span { class: "inline-flex items-center gap-1",
                                kbd { class: "px-1 py-0.5 rounded border border-border bg-background font-mono text-[10px]", "Esc" }
                                "{crate::stores::ui::i18n::tr(\"common.close\")}"
                            }
                        }
                        span { "{total} results" }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_context(is_authenticated: bool, privacy_lock_configured: bool) -> PaletteContext {
        PaletteContext {
            is_authenticated,
            pubkey: is_authenticated
                .then(|| nostr::key::Keys::generate().public_key().to_hex()),
            is_dark_mode: false,
            privacy_lock_configured,
        }
    }

    #[test]
    fn command_palette_fuzzy_search_ranks_routes_settings_and_actions() {
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let _rt_guard = dioxus::core::RuntimeGuard::new(vdom.runtime());

        let entries = build_command_entries(&sample_context(true, true));
        assert!(entries.iter().any(|e| e.id == "action-new-post"));
        assert!(entries.iter().any(|e| e.id == "action-toggle-theme"));
        assert!(entries.iter().any(|e| e.id == "action-lock-app"));
        assert!(entries.iter().any(|e| e.id == "action-search-nostr"));
        assert!(entries.iter().any(|e| e.id == "action-explore"));
        assert!(entries.iter().any(|e| e.id == "action-relays"));
        assert!(entries.iter().any(|e| e.id == "settings-privacy-network"));

        // Substring/prefix ranking puts Relays at top for "relays"
        let relay_hits = filter_command_entries(&entries, "relays");
        assert_eq!(relay_hits[0].id, "action-relays");

        // Subsequence fuzzy match ("drk thm" -> "Switch to Dark Theme")
        let theme_hits = filter_command_entries(&entries, "drk thm");
        assert!(
            theme_hits.iter().any(|e| e.id == "action-toggle-theme"),
            "expected fuzzy query 'drk thm' to match theme toggle"
        );

        // Settings catalog keyword search ("quiet hours" -> notifications settings)
        let qh_hits = filter_command_entries(&entries, "quiet hours");
        assert!(
            qh_hits
                .iter()
                .any(|e| e.id == "settings-notifications-os-alerts"),
            "expected 'quiet hours' to match settings catalog entry"
        );

        // Signed-out context omits auth-only New Post and Lock App when unconfigured
        let guest_entries = build_command_entries(&sample_context(false, false));
        assert!(!guest_entries.iter().any(|e| e.id == "action-new-post"));
        assert!(!guest_entries.iter().any(|e| e.id == "action-lock-app"));
    }

    #[test]
    fn keyboard_index_wraps_around_cleanly() {
        assert_eq!(step_selected_index(0, 0, 1), 0);
        assert_eq!(step_selected_index(0, 0, -1), 0);
        assert_eq!(step_selected_index(0, 1, 1), 0);
        assert_eq!(step_selected_index(0, 1, -1), 0);
        assert_eq!(step_selected_index(0, 5, 1), 1);
        assert_eq!(step_selected_index(4, 5, 1), 0);
        assert_eq!(step_selected_index(0, 5, -1), 4);
        assert_eq!(step_selected_index(2, 5, -1), 1);
        // Out-of-bounds current index normalizes safely
        assert_eq!(step_selected_index(9, 5, 1), 0);
    }

    #[test]
    fn privacy_lock_gate_blocks_opening_palette_when_app_locked() {
        assert!(next_palette_open_state(false, false));
        assert!(!next_palette_open_state(true, false));
        assert!(!next_palette_open_state(false, true));
        assert!(!next_palette_open_state(true, true));
    }
}
