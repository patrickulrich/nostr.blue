//! Quick Account Switcher panel & Desktop/Tablet popover.
//!
//! Powered by `account_roster::load_roster()` and pre-validated switching via
//! `auth_store::switch_to_account()`. Zero vertical-chunk imports so `main.wasm`
//! stays isolated from all 14 `wasm-split` chunks (`welcome`, `extras`, etc.).

use crate::components::icons::{
    CheckIcon, LogOutIcon, PlusIcon, SettingsIcon, UserIcon, UsersIcon, XIcon,
};
use crate::components::{PopoverBackdrop, UserAvatar};
use crate::hooks::use_stale_guard;
use crate::routes::Route;
use crate::stores::account_roster::{self, RosterAccount};
use crate::stores::ui::back_navigation;
use crate::stores::{auth_store, profiles};
use crate::utils::format::format_npub_short;
use dioxus::prelude::*;

/// Reusable account-list + quick-actions body shared by the Desktop/Tablet
/// popover and the Phone slide-out navigation drawer.
#[component]
pub fn AccountSwitcherPanel(
    on_close: EventHandler<()>,
    #[props(default = false)] compact: bool,
) -> Element {
    let nav = navigator();
    let auth = auth_store::AUTH_STATE.read();
    let active_pk = auth.pubkey.clone();
    let is_authenticated = auth.is_authenticated;
    let _profile_ver = *profiles::PROFILE_CACHE_VERSION.read();

    let mut switching_pk = use_signal(|| Option::<String>::None);
    let mut signing_out = use_signal(|| false);
    let mut switch_error = use_signal(|| Option::<String>::None);
    let fetch_guard = use_stale_guard();

    let roster: Vec<RosterAccount> = account_roster::load_roster();

    // Hydrate any newly added roster entry that lacks cached Kind-0 metadata
    // (boot-time roster hydration already runs in `watchers.rs`).
    let missing_pks: Vec<String> = roster
        .iter()
        .filter(|acct| {
            profiles::get_cached_profile(&acct.pubkey_hex).is_none()
                && acct.display_name.is_none()
                && acct.picture.is_none()
        })
        .map(|acct| acct.pubkey_hex.clone())
        .collect();
    use_effect(use_reactive(&missing_pks, move |pks: Vec<String>| {
        if pks.is_empty() || !*crate::stores::nostr_client::CLIENT_INITIALIZED.peek() {
            return;
        }
        let stamp = fetch_guard.bump();
        spawn(async move {
            let pk_set: std::collections::HashSet<nostr::key::PublicKey> = pks
                .into_iter()
                .filter_map(|hex| nostr::key::PublicKey::from_hex(&hex).ok())
                .collect();
            if !pk_set.is_empty() {
                let _ = profiles::fetch_profiles_batch_native(pk_set).await;
            }
            let _ = fetch_guard.is_stale(stamp);
        });
    }));

    let busy = switching_pk.read().is_some() || *signing_out.read();

    rsx! {
        div { class: if compact { "flex flex-col space-y-2 p-2.5 bg-accent/25 border-b border-border" } else { "flex flex-col" },
            if let Some(err) = switch_error.read().as_ref() {
                div {
                    role: "alert",
                    class: "mx-2.5 mt-2 p-2.5 rounded-xl bg-destructive/10 border border-destructive/30 text-destructive text-xs flex items-start justify-between gap-2",
                    span { class: "flex-1 leading-snug", "{err}" }
                    button {
                        r#type: "button",
                        aria_label: "Dismiss error",
                        class: "p-0.5 rounded hover:bg-destructive/15 shrink-0 cursor-pointer",
                        onclick: move |_| switch_error.set(None),
                        XIcon { class: "w-3.5 h-3.5".to_string() }
                    }
                }
            }

            // Saved accounts list
            div { class: if compact { "max-h-56 overflow-y-auto scrollbar-styled space-y-1" } else { "max-h-72 overflow-y-auto scrollbar-styled p-2 space-y-1" },
                if roster.is_empty() {
                    div { class: "px-3 py-4 text-center text-xs text-muted-foreground",
                        "No saved accounts on this device yet."
                    }
                } else {
                    for acct in roster.iter() {
                        {
                            let pk_hex = acct.pubkey_hex.clone();
                            let is_active = active_pk
                                .as_deref()
                                .is_some_and(|a| a.eq_ignore_ascii_case(&pk_hex));
                            let is_row_busy = switching_pk
                                .read()
                                .as_deref()
                                .is_some_and(|s| s.eq_ignore_ascii_case(&pk_hex));
                            let live_profile = profiles::get_profile_tracked(&pk_hex);
                            let display_name = live_profile
                                .as_ref()
                                .and_then(profiles::display_name_or_name)
                                .or_else(|| acct.display_name.clone())
                                .unwrap_or_else(|| format_npub_short(&pk_hex));
                            let picture = live_profile
                                .as_ref()
                                .and_then(|p| p.picture.clone())
                                .or_else(|| acct.picture.clone());
                            let nip05 = live_profile
                                .as_ref()
                                .and_then(|p| p.nip05.clone())
                                .or_else(|| acct.nip05.clone())
                                .map(|n| n.trim().strip_prefix("_@").unwrap_or(n.trim()).to_string())
                                .filter(|n| !n.is_empty());
                            let method_label = acct.method.label();
                            let sub_line = match nip05 {
                                Some(ref n) => format!("{n} · {method_label}"),
                                None => format!("{} · {method_label}", format_npub_short(&pk_hex)),
                            };
                            let pk_for_click = pk_hex.clone();

                            rsx! {
                                button {
                                    key: "{pk_hex}",
                                    r#type: "button",
                                    disabled: busy || is_active,
                                    class: if is_active {
                                        "w-full px-2.5 py-2 rounded-xl flex items-center gap-2.5 text-start bg-primary/10 border border-primary/25 transition"
                                    } else {
                                        "w-full px-2.5 py-2 rounded-xl flex items-center gap-2.5 text-start hover:bg-accent/80 border border-transparent transition cursor-pointer disabled:opacity-60"
                                    },
                                    onclick: move |_| {
                                        if is_active || switching_pk.peek().is_some() || *signing_out.peek() {
                                            return;
                                        }
                                        let target = pk_for_click.clone();
                                        switching_pk.set(Some(target.clone()));
                                        switch_error.set(None);
                                        spawn(async move {
                                            match auth_store::switch_to_account(&target).await {
                                                Ok(()) => {
                                                    switching_pk.set(None);
                                                    on_close.call(());
                                                }
                                                Err(e) => {
                                                    switching_pk.set(None);
                                                    switch_error.set(Some(e));
                                                }
                                            }
                                        });
                                    },
                                    UserAvatar {
                                        picture,
                                        name: display_name.clone(),
                                        author_pubkey: Some(pk_hex.clone()),
                                        class: "w-8 h-8 rounded-full shrink-0".to_string(),
                                    }
                                    div { class: "min-w-0 flex-1",
                                        div { class: "flex items-center gap-1.5",
                                            span { class: "text-xs font-semibold text-foreground truncate",
                                                "{display_name}"
                                            }
                                            if is_active {
                                                span { class: "px-1.5 py-0.5 text-[10px] font-semibold rounded-full bg-primary/15 text-primary shrink-0",
                                                    "Active"
                                                }
                                            }
                                        }
                                        div { class: "text-[11px] text-muted-foreground truncate",
                                            "{sub_line}"
                                        }
                                    }
                                    if is_row_busy {
                                        span { class: "inline-block w-4 h-4 border-2 border-primary border-t-transparent rounded-full animate-spin shrink-0" }
                                    } else if is_active {
                                        CheckIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Action footer
            div { class: if compact { "pt-1.5 border-t border-border/70 space-y-0.5" } else { "p-2 border-t border-border space-y-0.5" },
                if let Some(ref pk) = active_pk {
                    {
                        let profile_route = Route::AddressViewer {
                            address: crate::utils::nips::nip19_urls::profile_route_id(pk),
                        };
                        rsx! {
                            Link {
                                to: profile_route,
                                onclick: move |_| on_close.call(()),
                                class: "w-full px-2.5 py-2 rounded-xl text-xs font-medium text-foreground hover:bg-accent flex items-center gap-2.5 transition",
                                UserIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                                "View Profile"
                            }
                        }
                    }
                }
                button {
                    r#type: "button",
                    disabled: busy,
                    class: "w-full px-2.5 py-2 rounded-xl text-xs font-medium text-foreground hover:bg-accent flex items-center gap-2.5 transition cursor-pointer disabled:opacity-50",
                    onclick: move |_| {
                        on_close.call(());
                        back_navigation::open_add_account_modal();
                    },
                    PlusIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                    "Add account"
                }
                button {
                    r#type: "button",
                    disabled: busy,
                    class: "w-full px-2.5 py-2 rounded-xl text-xs font-medium text-foreground hover:bg-accent flex items-center gap-2.5 transition cursor-pointer disabled:opacity-50",
                    onclick: move |_| {
                        on_close.call(());
                        nav.push(Route::Settings {});
                    },
                    SettingsIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                    "Manage accounts"
                }
                if is_authenticated {
                    button {
                        r#type: "button",
                        disabled: busy,
                        class: "w-full px-2.5 py-2 rounded-xl text-xs font-medium text-destructive hover:bg-destructive/10 flex items-center gap-2.5 transition cursor-pointer disabled:opacity-50",
                        onclick: move |_| {
                            if *signing_out.peek() {
                                return;
                            }
                            signing_out.set(true);
                            switch_error.set(None);
                            let nav = nav;
                            spawn(async move {
                                match auth_store::logout().await {
                                    Ok(()) => {
                                        signing_out.set(false);
                                        on_close.call(());
                                        nav.push(Route::Explore { dvm: None });
                                    }
                                    Err(e) => {
                                        signing_out.set(false);
                                        switch_error.set(Some(format!("Sign out failed: {e}")));
                                    }
                                }
                            });
                        },
                        LogOutIcon { class: "w-4 h-4 shrink-0".to_string() }
                        if *signing_out.read() { "Signing out…" } else { "Sign out" }
                    }
                }
            }
        }
    }
}

/// Desktop & Tablet root-level Account Switcher popover anchored above the
/// sidebar/rail footer (escapes sidebar `overflow-y` clipping).
#[component]
pub fn AccountSwitcherPopover() -> Element {
    let mut open = back_navigation::ACCOUNT_SWITCHER_OPEN.signal();
    if !*open.read() {
        return rsx! {};
    }
    rsx! {
        PopoverBackdrop {
            on_close: move |_| open.set(false),
            z_class: "z-40".to_string(),
            stop_propagation: false,
            class: Some("hidden sm:block bg-background/45 backdrop-blur-[2px]".to_string()),
            div {
                class: "fixed w-[296px] rounded-2xl bg-card/95 backdrop-blur-xl border border-border shadow-2xl overflow-hidden start-[calc(max(0px,(100vw-1600px)/2)+84px)] lg:start-[calc(max(0px,(100vw-1600px)/2)+12px)]",
                style: "bottom: calc(4.25rem + var(--persistent-player-offset, 0px));",
                onclick: move |e| e.stop_propagation(),
                div { class: "flex items-center justify-between px-3.5 py-2.5 border-b border-border",
                    div { class: "flex items-center gap-2",
                        UsersIcon { class: "w-4 h-4 text-primary".to_string() }
                        span { class: "text-xs font-bold text-foreground", "Accounts" }
                    }
                    button {
                        r#type: "button",
                        aria_label: "Close account switcher",
                        class: "p-1 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                        onclick: move |_| open.set(false),
                        XIcon { class: "w-3.5 h-3.5".to_string() }
                    }
                }
                AccountSwitcherPanel {
                    on_close: move |_| open.set(false),
                }
            }
        }
    }
}
