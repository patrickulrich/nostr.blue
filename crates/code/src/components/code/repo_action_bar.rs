//! Repository Action Bar Component
//!
//! Displays action buttons for a repository: Watch (NIP-51 Kind 10018),
//! Star (NIP-25 Kind 7), Fork, Zap, and Share.
//! Desktop: horizontal button row. Mobile: dropdown menu with backdrop dismissal.
use crate::components::code::zap_distribution::ZapDistribution;
use crate::components::icons;
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::{Modal, PopoverBackdrop, ShareModal, ShareTarget, ZapModal};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::services::git_hosting::repository::publish_fork;
use crate::services::git_hosting::stars::{
    check_user_star, fetch_star_count, publish_star, remove_star, toggle_watch_repo_on_relays,
};
use crate::stores::code_store::{is_repo_starred, is_repo_watched};
use crate::stores::nostr_client::HAS_SIGNER;
use crate::utils::format::format_npub_short;
use crate::utils::nip34::Repository;
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostr_sdk::prelude::*;

fn fork_error_message(error: &str) -> String {
    let lower = error.to_ascii_lowercase();
    if lower.contains("client not initialized") {
        "Nostr client is still starting up. Try forking again in a moment".to_string()
    } else if lower.contains("invalid original event id") {
        "This repository is missing a valid source reference, so it cannot be forked".to_string()
    } else if lower.contains("failed to build event") {
        "Could not prepare the fork announcement".to_string()
    } else if lower.contains("failed to publish fork") || lower.contains("failed to publish") {
        "Could not publish the fork announcement to relays".to_string()
    } else if lower.contains("no signer attached") {
        "Connect your signer before forking this repository".to_string()
    } else {
        "Fork failed. Please try again".to_string()
    }
}

/// Generate a kebab-case d-tag identifier from the fork name
fn generate_fork_id(name: &str, fallback_id: &str) -> String {
    let now = crate::platform::timestamp::now_secs();
    let slug: String = name
        .trim()
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let slug: String = slug
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    if slug.is_empty() {
        format!("{fallback_id}-fork-{now}")
    } else {
        format!("{slug}-{now}")
    }
}

/// Repository action bar with Watch, Star, Fork, Zap, Share buttons
#[allow(clippy::clone_on_copy)]
#[component]
pub fn RepoActionBar(repo: Repository, naddr: String) -> Element {
    let open = use_signal(|| true);
    let toast = consume_toast();
    let mut show_zap_modal = use_signal(|| false);
    let mut is_starred = use_signal(|| false);
    let mut star_count = use_signal(|| repo.star_count);
    let mut is_watching = use_signal(|| false);
    let mut star_loading = use_signal(|| false);
    let star_gen = use_stale_guard();
    let mut show_actions_menu = use_signal(|| false);

    let mut repo_pubkey_signal = use_signal(|| repo.pubkey.clone());
    let mut repo_id_signal = use_signal(|| repo.id.clone());
    let mut fork_event_id = use_signal(|| repo.event_id.clone());
    let mut fork_repo_name = use_signal(|| repo.name.clone());
    let mut fork_repo_desc = use_signal(|| repo.description.clone());
    let mut fork_clone_urls = use_signal(|| repo.clone.clone());
    let mut fork_repo_euc = use_signal(|| repo.euc.clone());
    let mut fork_repo_relays = use_signal(|| repo.relays.clone());

    // Sync signals strictly inside use_effect (never mutate signals in render body)
    let repo_sync_key = (
        repo.pubkey.clone(),
        repo.id.clone(),
        repo.event_id.clone(),
        repo.star_count,
    );
    let repo_for_sync = repo.clone();
    use_effect(use_reactive(&repo_sync_key, move |(pk, id, eid, sc)| {
        if *repo_pubkey_signal.peek() != pk {
            repo_pubkey_signal.set(pk);
        }
        if *repo_id_signal.peek() != id {
            repo_id_signal.set(id);
        }
        if *fork_event_id.peek() != eid {
            fork_event_id.set(eid);
        }
        if sc > 0 && *star_count.peek() != sc {
            star_count.set(sc);
        }
        if *fork_repo_name.peek() != repo_for_sync.name {
            fork_repo_name.set(repo_for_sync.name.clone());
        }
        if *fork_repo_desc.peek() != repo_for_sync.description {
            fork_repo_desc.set(repo_for_sync.description.clone());
        }
        if *fork_clone_urls.peek() != repo_for_sync.clone {
            fork_clone_urls.set(repo_for_sync.clone.clone());
        }
        if *fork_repo_euc.peek() != repo_for_sync.euc {
            fork_repo_euc.set(repo_for_sync.euc.clone());
        }
        if *fork_repo_relays.peek() != repo_for_sync.relays {
            fork_repo_relays.set(repo_for_sync.relays.clone());
        }
    }));

    let coordinate = use_memo(move || {
        let pubkey_str = repo_pubkey_signal.read();
        let id_str = repo_id_signal.read();
        PublicKey::from_hex(&pubkey_str)
            .ok()
            .map(|pk| Coordinate::new(Kind::GitRepoAnnouncement, pk).identifier(&*id_str))
    });

    // Hydrate user star status + real relay star count
    use_effect(move || {
        let client_ready = *crate::stores::nostr_client::CLIENT_INITIALIZED.read();
        is_starred.set(false);
        let generation = star_gen.bump();
        let Some(coord) = coordinate.read().clone() else {
            return;
        };
        let coord_str = format!(
            "{}:{}:{}",
            coord.kind.as_u16(),
            coord.public_key.to_hex(),
            coord.identifier,
        );
        if is_repo_starred(&coord_str) {
            is_starred.set(true);
        }
        if !client_ready {
            return;
        }
        let coord_count = coord.clone();
        spawn(async move {
            let (user_res, count_res) =
                futures::join!(check_user_star(&coord), fetch_star_count(&coord_count));
            if star_gen.current() != generation {
                return;
            }
            if let Ok(starred) = user_res {
                is_starred.set(starred);
            }
            if let Ok(count) = count_res {
                star_count.set(count);
            }
        });
    });

    // Sync watch state using canonical "30617:<pubkey>:<id>" coordinate
    use_effect(move || {
        let pubkey = repo_pubkey_signal.read().clone();
        let id = repo_id_signal.read().clone();
        let coord_str = format!("{}:{}:{}", Kind::GitRepoAnnouncement.as_u16(), pubkey, id);
        is_watching.set(is_repo_watched(&coord_str));
    });

    let handle_star = move |_| {
        if *star_loading.peek() {
            return;
        }
        star_loading.set(true);
        let current_gen = star_gen.bump();
        if !*HAS_SIGNER.read() {
            star_loading.set(false);
            toast.warning(
                "Sign in to star repositories".to_string(),
                ToastOptions::new(),
            );
            return;
        }
        let Some(coord) = coordinate.read().clone() else {
            star_loading.set(false);
            return;
        };
        let currently_starred = *is_starred.read();
        spawn(async move {
            let result = if currently_starred {
                remove_star(&coord).await
            } else {
                publish_star(&coord).await.map(|_| ())
            };
            if star_gen.current() != current_gen {
                star_loading.set(false);
                return;
            }
            match result {
                Ok(_) => {
                    is_starred.set(!currently_starred);
                    let current = *star_count.peek();
                    if currently_starred {
                        star_count.set(current.saturating_sub(1));
                    } else {
                        star_count.set(current.saturating_add(1));
                    }
                }
                Err(e) => {
                    log::error!("Star action failed: {e}");
                    toast.error(format!("Failed to update star: {e}"), ToastOptions::new());
                }
            }
            star_loading.set(false);
        });
    };

    let handle_watch = move |_| {
        let currently_watching = *is_watching.read();
        let next_watching = !currently_watching;
        is_watching.set(next_watching);
        if let Some(coord) = coordinate.read().clone() {
            spawn(async move {
                if let Err(e) = toggle_watch_repo_on_relays(&coord, next_watching).await {
                    log::warn!("NIP-51 Kind 10018 watch sync failed: {e}");
                }
            });
        } else {
            let coord_str = format!(
                "{}:{}:{}",
                Kind::GitRepoAnnouncement.as_u16(),
                repo_pubkey_signal.read(),
                repo_id_signal.read()
            );
            if next_watching {
                crate::stores::code_store::watch_repo(&coord_str);
            } else {
                crate::stores::code_store::unwatch_repo(&coord_str);
            }
        }
        if next_watching {
            toast.success("Watching repository".to_string(), ToastOptions::new());
        }
    };

    let mut show_share_modal = use_signal(|| false);
    let handle_share = move |_| {
        show_share_modal.set(true);
    };

    let mut fork_loading = use_signal(|| false);
    let mut show_fork_modal = use_signal(|| false);
    let mut fork_form_name = use_signal(String::new);
    let mut fork_form_desc = use_signal(String::new);
    let mut fork_form_clone_urls = use_signal(String::new);

    let handle_fork = move |_| {
        if !*HAS_SIGNER.read() {
            toast.warning(
                "Sign in to fork repositories".to_string(),
                ToastOptions::new(),
            );
            return;
        }
        let name = fork_repo_name.read().clone();
        let id = repo_id_signal.read().clone();
        let desc = fork_repo_desc.read().clone();
        let urls = fork_clone_urls.read().clone();
        fork_form_name.set(
            name.as_deref()
                .map(|n| format!("{n} (fork)"))
                .unwrap_or_else(|| format!("{id}-fork")),
        );
        fork_form_desc.set(desc.unwrap_or_default());
        fork_form_clone_urls.set(urls.join("\n"));
        show_fork_modal.set(true);
    };

    let handle_fork_submit = move |_| {
        if *fork_loading.peek() {
            return;
        }
        fork_loading.set(true);
        let event_id = fork_event_id.read().clone();
        let id = repo_id_signal.read().clone();
        let upstream_coord = coordinate.read().clone();
        let upstream_euc = fork_repo_euc.read().clone();
        let upstream_relay = fork_repo_relays.read().first().cloned();
        let upstream_clone = fork_clone_urls.read().first().cloned();
        let form_name = fork_form_name.read().clone();
        let form_desc = fork_form_desc.read().clone();
        let form_urls_raw = fork_form_clone_urls.read().clone();
        spawn(async move {
            let fork_id = generate_fork_id(&form_name, &id);
            let fork_name = (!form_name.trim().is_empty()).then(|| form_name.trim().to_string());
            let fork_desc = (!form_desc.trim().is_empty()).then(|| form_desc.trim().to_string());
            let urls: Vec<String> = form_urls_raw
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect();
            if urls.is_empty() {
                toast.error(
                    "At least one clone URL is required".to_string(),
                    ToastOptions::new(),
                );
                fork_loading.set(false);
                return;
            }
            let url_refs: Vec<&str> = urls.iter().map(|s| s.as_str()).collect();
            match publish_fork(
                &event_id,
                upstream_coord.as_ref(),
                upstream_relay.as_deref(),
                upstream_euc.as_deref(),
                upstream_clone.as_deref(),
                &fork_id,
                fork_name.as_deref(),
                fork_desc.as_deref(),
                &url_refs,
            )
            .await
            {
                Ok(_event_id) => {
                    toast.success(
                        "Repository forked! Redirecting...".to_string(),
                        ToastOptions::new(),
                    );
                    show_fork_modal.set(false);
                    if let Ok(pubkey) = crate::stores::nostr_client::get_cached_pubkey() {
                        let coord = Coordinate::new(Kind::GitRepoAnnouncement, pubkey)
                            .identifier(&fork_id);
                        if let Ok(new_naddr) = coord.to_bech32() {
                            let nav = navigator();
                            nav.push(crate::route_paths::address(&(new_naddr)));
                        }
                    }
                }
                Err(e) => {
                    log::error!("fork failed: {e}");
                    toast.error(fork_error_message(&e), ToastOptions::new());
                }
            }
            fork_loading.set(false);
        });
    };

    let handle_zap = move |_| {
        if !*HAS_SIGNER.read() {
            toast.warning(
                "Sign in to zap repositories".to_string(),
                ToastOptions::new(),
            );
            return;
        }
        show_zap_modal.set(true);
    };

    let star_text = if *is_starred.read() { "Starred" } else { "Star" };
    let watch_text = if *is_watching.read() { "Unwatch" } else { "Watch" };
    let repo_coord_str = format!(
        "{}:{}:{}",
        Kind::GitRepoAnnouncement.as_u16(),
        repo.pubkey,
        repo.id
    );

    rsx! {
        div { class: "flex items-center gap-2",
            div { class: "hidden lg:flex items-center gap-2",
                ActionButton {
                    icon: ActionIcon::Eye,
                    label: "{watch_text}",
                    count: None,
                    active: *is_watching.read(),
                    disabled: false,
                    loading: false,
                    onclick: handle_watch.clone(),
                }
                ActionButton {
                    icon: if *is_starred.read() { ActionIcon::StarFilled } else { ActionIcon::Star },
                    label: "{star_text}",
                    count: Some(*star_count.read()),
                    active: *is_starred.read(),
                    disabled: !*HAS_SIGNER.read(),
                    loading: *star_loading.read(),
                    onclick: handle_star.clone(),
                }
                ActionButton {
                    icon: ActionIcon::GitFork,
                    label: "Fork",
                    count: None,
                    active: false,
                    disabled: !*HAS_SIGNER.read(),
                    loading: *fork_loading.read(),
                    onclick: handle_fork,
                }
                ActionButton {
                    icon: ActionIcon::Zap,
                    label: "Zap",
                    count: None,
                    active: false,
                    disabled: !*HAS_SIGNER.read(),
                    loading: false,
                    onclick: handle_zap,
                }
                ActionButton {
                    icon: ActionIcon::Share,
                    label: "Share",
                    count: None,
                    active: false,
                    disabled: false,
                    loading: false,
                    onclick: handle_share.clone(),
                }
            }
            div { class: "lg:hidden relative",
                button {
                    r#type: "button",
                    class: "flex items-center gap-2 px-3 py-1.5 text-sm border border-border rounded-lg bg-muted hover:bg-accent transition",
                    aria_expanded: if *show_actions_menu.read() { "true" } else { "false" },
                    onclick: move |_| {
                        let current = *show_actions_menu.read();
                        show_actions_menu.set(!current);
                    },
                    "Actions"
                    icons::ChevronDownIcon { class: "w-4 h-4".to_string() }
                }
                if *show_actions_menu.read() {
                    PopoverBackdrop {
                        on_close: move |_| show_actions_menu.set(false),
                    }
                    div {
                        class: "absolute right-0 top-full mt-1 w-48 bg-popover border border-border rounded-xl shadow-lg z-50 overflow-hidden",
                        onclick: move |_| show_actions_menu.set(false),
                        MobileMenuItem {
                            icon: ActionIcon::Eye,
                            label: "{watch_text}",
                            onclick: handle_watch,
                        }
                        MobileMenuItem {
                            icon: if *is_starred.read() { ActionIcon::StarFilled } else { ActionIcon::Star },
                            label: "{star_text} ({star_count})",
                            loading: *star_loading.read(),
                            disabled: !*HAS_SIGNER.read(),
                            onclick: handle_star,
                        }
                        MobileMenuItem {
                            icon: ActionIcon::GitFork,
                            label: "Fork",
                            disabled: !*HAS_SIGNER.read() || *fork_loading.read(),
                            loading: *fork_loading.read(),
                            onclick: handle_fork,
                        }
                        MobileMenuItem {
                            icon: ActionIcon::Zap,
                            label: "Zap",
                            disabled: !*HAS_SIGNER.read(),
                            onclick: handle_zap,
                        }
                        MobileMenuItem {
                            icon: ActionIcon::Share,
                            label: "Share",
                            onclick: handle_share,
                        }
                    }
                }
            }
            if *show_zap_modal.read() {
                if !repo.zap_splits.is_empty() {
                    ZapDistribution {
                        zap_splits: repo.zap_splits.clone(),
                        repo_event_id: repo.event_id.clone(),
                        repo_coordinate: Some(repo_coord_str.clone()),
                        repo_relays: repo.relays.clone(),
                        on_close: move |_| show_zap_modal.set(false),
                    }
                } else {
                    {
                        let profile = crate::stores::profiles::get_cached_profile_tracked(&repo.pubkey);
                        let recipient_name = profile
                            .as_ref()
                            .and_then(|p| p.resolved_name())
                            .unwrap_or_else(|| format_npub_short(&repo.pubkey));
                        let lud16 = profile.as_ref().and_then(|p| p.lud16.clone());
                        let lud06 = profile.as_ref().and_then(|p| p.lud06.clone());
                        rsx! {
                            ZapModal {
                                recipient_pubkey: repo.pubkey.clone(),
                                recipient_name: recipient_name,
                                lud16: lud16,
                                lud06: lud06,
                                event_id: Some(repo.event_id.clone()),
                                on_close: move |_| show_zap_modal.set(false),
                            }
                        }
                    }
                }
            }
            if *show_fork_modal.read() {
                Modal {
                    open: open,
                    size: ModalSize::Md,
                    class: "bg-background p-6 shadow-lg max-h-[90vh] overflow-y-auto scrollbar-styled".to_string(),
                    on_close: move |_| {
                        if !*fork_loading.peek() {
                            show_fork_modal.set(false);
                        }
                    },
                    div { class: "flex justify-between items-center mb-6",
                        DialogTitle { class: "text-xl font-bold", "Fork Repository" }
                        button {
                            r#type: "button",
                            aria_label: "Close",
                            class: "p-1.5 hover:bg-accent rounded-lg transition text-muted-foreground hover:text-foreground disabled:opacity-50",
                            disabled: *fork_loading.read(),
                            onclick: move |_| {
                                if !*fork_loading.peek() {
                                    show_fork_modal.set(false);
                                }
                            },
                            icons::CloseIcon { class: "w-4 h-4".to_string() }
                        }
                    }
                    div { class: "space-y-4",
                        div {
                            label { class: "block text-sm font-medium mb-2", "Fork Name" }
                            input {
                                class: "w-full px-3 py-2 bg-background border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-primary",
                                r#type: "text",
                                placeholder: "my-project-fork",
                                maxlength: "200",
                                value: "{fork_form_name}",
                                oninput: move |e| fork_form_name.set(e.value()),
                            }
                        }
                        div {
                            label { class: "block text-sm font-medium mb-2", "Description (optional)" }
                            textarea {
                                class: "w-full px-3 py-2 bg-background border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-primary resize-none",
                                rows: "3",
                                placeholder: "A brief description of this fork",
                                maxlength: "500",
                                value: "{fork_form_desc}",
                                oninput: move |e| fork_form_desc.set(e.value()),
                            }
                        }
                        div {
                            label { class: "block text-sm font-medium mb-2", "Clone URLs (one per line)" }
                            textarea {
                                class: "w-full px-3 py-2 bg-background border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-primary resize-none font-mono text-sm",
                                rows: "3",
                                placeholder: "https://example.com/repo.git",
                                value: "{fork_form_clone_urls}",
                                oninput: move |e| fork_form_clone_urls.set(e.value()),
                            }
                            p { class: "text-xs text-muted-foreground mt-1",
                                "Enter the clone URLs for your fork, one per line."
                            }
                        }
                        div { class: "flex gap-3 justify-end pt-2",
                            button {
                                r#type: "button",
                                class: "px-4 py-2 text-muted-foreground hover:text-foreground",
                                disabled: *fork_loading.read(),
                                onclick: move |_| {
                                    if !*fork_loading.peek() {
                                        show_fork_modal.set(false);
                                    }
                                },
                                "Cancel"
                            }
                            button {
                                r#type: "button",
                                class: "px-6 py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 disabled:opacity-50 flex items-center gap-2",
                                disabled: *fork_loading.read(),
                                onclick: handle_fork_submit,
                                if *fork_loading.read() {
                                    icons::SpinnerIcon { class: "w-4 h-4 animate-spin".to_string() }
                                    "Forking..."
                                } else {
                                    icons::GitForkIcon { class: "w-4 h-4".to_string() }
                                    "Fork Repository"
                                }
                            }
                        }
                    }
                }
            }
            if *show_share_modal.read() {
                ShareModal {
                    target: ShareTarget::repository(
                        repo.display_name().to_string(),
                        naddr.clone(),
                    ),
                    show_qr: true,
                    on_close: move |_| show_share_modal.set(false),
                }
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum ActionIcon {
    Eye,
    Star,
    StarFilled,
    GitFork,
    Zap,
    Share,
}
impl ActionIcon {
    fn render(self) -> Element {
        let cls = "w-4 h-4".to_string();
        match self {
            Self::Eye => rsx! { icons::EyeIcon { class: cls } },
            Self::Star => rsx! { icons::StarIcon { class: cls } },
            Self::StarFilled => rsx! { icons::StarFilledIcon { class: cls } },
            Self::GitFork => rsx! { icons::GitForkIcon { class: cls } },
            Self::Zap => rsx! { icons::ZapIcon { class: cls } },
            Self::Share => rsx! { icons::ShareIcon { class: cls } },
        }
    }
}

#[component]
fn ActionButton(
    icon: ActionIcon,
    label: String,
    count: Option<u32>,
    active: bool,
    disabled: bool,
    loading: bool,
    onclick: EventHandler<MouseEvent>,
) -> Element {
    let base_class = if active {
        "flex items-center gap-1.5 px-3 py-1.5 text-sm border border-primary bg-primary/10 text-primary rounded-lg transition"
    } else if disabled {
        "flex items-center gap-1.5 px-3 py-1.5 text-sm border border-border bg-muted text-muted-foreground rounded-lg cursor-not-allowed opacity-50"
    } else {
        "flex items-center gap-1.5 px-3 py-1.5 text-sm border border-border bg-muted hover:bg-accent text-foreground rounded-lg transition cursor-pointer"
    };
    rsx! {
        button {
            r#type: "button",
            class: "{base_class}",
            disabled: disabled || loading,
            onclick: move |e| {
                if !disabled && !loading {
                    onclick.call(e);
                }
            },
            if loading {
                icons::SpinnerIcon { class: "w-4 h-4 animate-spin".to_string() }
            } else {
                {icon.render()}
            }
            span { "{label}" }
            if let Some(c) = count {
                span { class: "ml-1 px-1.5 py-0.5 text-xs rounded-full bg-background",
                    "{c}"
                }
            }
        }
    }
}

#[component]
fn MobileMenuItem(
    icon: ActionIcon,
    label: String,
    #[props(default = false)] disabled: bool,
    #[props(default = false)] loading: bool,
    onclick: EventHandler<MouseEvent>,
) -> Element {
    let is_disabled = disabled || loading;
    let button_class = if is_disabled {
        "w-full flex items-center gap-2 px-3 py-2 text-sm text-muted-foreground opacity-50 cursor-not-allowed text-left"
    } else {
        "w-full flex items-center gap-2 px-3 py-2 text-sm hover:bg-accent transition text-left"
    };
    rsx! {
        button {
            r#type: "button",
            class: "{button_class}",
            disabled: is_disabled,
            onclick: move |e| {
                if !is_disabled {
                    onclick.call(e);
                }
            },
            if loading {
                icons::SpinnerIcon { class: "w-4 h-4 animate-spin".to_string() }
            } else {
                {icon.render()}
            }
            span { "{label}" }
        }
    }
}
