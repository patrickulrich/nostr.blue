//! Quiet Follows Hygiene Page (`/lists/quiet-follows`)
//! Scans followed accounts (`kind 3`) for long inactivity or NIP-62 vanishes,
//! allowing users to archive them into a private People List or unfollow cleanly.
use crate::components::icons::{
    ArrowLeftIcon, LockIcon, RefreshIcon, SparklesIcon, UsersIcon,
};
use crate::components::{AuthorHeader, ConfirmModal, PublishQueueIndicator};
use crate::hooks::{use_author_metadata, use_stale_guard};
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::routes::Route;
use crate::stores::auth_store;
use crate::stores::nostr_client::{self, HAS_SIGNER};
use crate::stores::replaceable_publish::{publish_verified_replaceable, ListMutation};
use crate::stores::social::lists_store::{
    create_list_hybrid, scan_quiet_follows, ListPrivacyMode, QuietFollowCandidate,
};
use crate::utils::format::format_npub_short;
use dioxus::prelude::*;
use nostr::event::Kind;
use nostr::key::PublicKey;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostrblue_protocol::list_kinds::NAMED_PEOPLE;
use std::collections::HashSet;
use std::time::Duration;

#[component]
pub fn ListsQuietFollows() -> Element {
    let toast = consume_toast();
    let is_authenticated = auth_store::AUTH_STATE.read().is_authenticated;
    let mut quiet_days = use_signal(|| 90u64);
    let mut candidates = use_signal(Vec::<QuietFollowCandidate>::new);
    let mut selected = use_signal(HashSet::<String>::new);
    let mut loading = use_signal(|| true);
    let mut working = use_signal(|| false);
    let mut show_unfollow_confirm = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let guard = use_stale_guard();

    let run_scan = use_callback(move |days: u64| {
        if !*nostr_client::CLIENT_INITIALIZED.peek() {
            return;
        }
        let stamp = guard.bump();
        loading.set(true);
        error.set(None);
        selected.set(HashSet::new());
        spawn(async move {
            match scan_quiet_follows(days).await {
                Ok(found) => {
                    if !guard.is_stale(stamp) {
                        candidates.set(found);
                    }
                }
                Err(e) => {
                    if !guard.is_stale(stamp) {
                        error.set(Some(e));
                    }
                }
            }
            if !guard.is_stale(stamp) {
                loading.set(false);
            }
        });
    });

    use_effect(move || {
        let client_ready = *nostr_client::CLIENT_INITIALIZED.read();
        let is_auth = auth_store::AUTH_STATE.read().is_authenticated;
        let has_signer = *HAS_SIGNER.read();
        let relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        let days = *quiet_days.read();
        if !client_ready || !is_auth {
            loading.set(false);
            return;
        }
        if has_signer && !relays_applied {
            loading.set(true);
            return;
        }
        run_scan.call(days);
    });

    let handle_archive_to_private_list = move |_| {
        let picked: Vec<String> = selected.peek().iter().cloned().collect();
        if picked.is_empty() || *working.peek() {
            return;
        }
        working.set(true);
        let days = *quiet_days.peek();
        let toast_api = toast;
        spawn(async move {
            let tags: Vec<Vec<String>> = picked
                .iter()
                .map(|pk| vec!["p".to_string(), pk.clone()])
                .collect();
            match create_list_hybrid(
                NAMED_PEOPLE,
                format!("Quiet Follows ({days}d)"),
                "Archived inactive accounts from follow list hygiene".to_string(),
                ListPrivacyMode::InteroperablePrivate,
                tags,
            )
            .await
            {
                Ok(_) => {
                    toast_api.success(
                        "Saved to Private People List".to_string(),
                        ToastOptions::new()
                            .description(format!("Archived {} account(s)", picked.len()))
                            .duration(Duration::from_secs(3))
                            .permanent(false),
                    );
                    selected.set(HashSet::new());
                }
                Err(e) => {
                    toast_api.error(
                        "Archive failed".to_string(),
                        ToastOptions::new()
                            .description(e)
                            .duration(Duration::from_secs(3))
                            .permanent(false),
                    );
                }
            }
            working.set(false);
        });
    };

    let execute_batch_unfollow = move |_| {
        show_unfollow_confirm.set(false);
        let picked: Vec<String> = selected.peek().iter().cloned().collect();
        if picked.is_empty() || *working.peek() {
            return;
        }
        let target_pks: HashSet<PublicKey> = picked
            .iter()
            .filter_map(|raw| {
                crate::utils::nips::nip19::normalize_pubkey(raw)
                    .ok()
                    .and_then(|hex| PublicKey::from_hex(&hex).ok())
            })
            .collect();
        if target_pks.is_empty() {
            return;
        }
        working.set(true);
        let toast_api = toast;
        spawn(async move {
            let removed_hexes: HashSet<String> =
                target_pks.iter().map(|pk| pk.to_hex()).collect();
            let mutation = ListMutation::remove_where(move |tag| {
                tag.kind() == "p"
                    && tag
                        .content()
                        .and_then(|pk| PublicKey::parse(pk).ok())
                        .is_some_and(|pk| target_pks.contains(&pk))
            });
            match publish_verified_replaceable(
                Kind::ContactList,
                None,
                mutation,
                crate::stores::publish_queue::types::QueueEventType::Contacts,
            )
            .await
            {
                Ok(published) => {
                    nostr_client::invalidate_contacts_cache();
                    if published.changed {
                        let next_ver = nostr_client::CONTACTS_VERSION.peek().wrapping_add(1);
                        *nostr_client::CONTACTS_VERSION.write() = next_ver;
                    }
                    candidates.with_mut(|list| {
                        list.retain(|c| !removed_hexes.contains(&c.pubkey.to_ascii_lowercase()));
                    });
                    selected.set(HashSet::new());
                    toast_api.success(
                        "Unfollowed selected accounts".to_string(),
                        ToastOptions::new()
                            .description(format!(
                                "Removed {} account(s) from your follow list",
                                removed_hexes.len()
                            ))
                            .duration(Duration::from_secs(3))
                            .permanent(false),
                    );
                }
                Err(e) => {
                    toast_api.error(
                        "Unfollow failed".to_string(),
                        ToastOptions::new()
                            .description(e.to_string())
                            .duration(Duration::from_secs(4))
                            .permanent(false),
                    );
                }
            }
            working.set(false);
        });
    };

    let selected_count = selected.read().len();

    rsx! {
        div { class: "min-h-screen",
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top",
                div { class: "max-w-4xl mx-auto h-[52px] px-3 sm:px-5 flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2 min-w-0",
                        div { class: "lg:hidden shrink-0",
                            MobileMenuAvatarTrigger {}
                        }
                        Link {
                            to: Route::Lists {},
                            class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition",
                            ArrowLeftIcon { class: "w-4 h-4".to_string() }
                        }
                        h1 { class: "inline-flex items-center gap-2 text-base font-bold truncate",
                            SparklesIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                            "Quiet Follows Hygiene"
                        }
                    }
                    div { class: "flex items-center gap-1.5 shrink-0",
                        PublishQueueIndicator {}
                        button {
                            r#type: "button",
                            class: "p-2 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                            onclick: move |_| {
                                let d = *quiet_days.peek();
                                run_scan.call(d);
                            },
                            RefreshIcon { class: "w-4 h-4".to_string() }
                        }
                    }
                }
            }

            div { class: "max-w-4xl mx-auto px-3 sm:px-5 py-5 space-y-5",
                if !is_authenticated {
                    div { class: "text-center py-16 text-muted-foreground text-sm",
                        "Sign in to review your follow list."
                    }
                } else {
                    // Threshold pills + bulk archive action
                    div { class: "flex flex-wrap items-center justify-between gap-3",
                        div { class: "inline-flex items-center gap-1.5",
                            span { class: "text-xs text-muted-foreground mr-1", "Inactive for:" }
                            for days in [30u64, 90, 180] {
                                button {
                                    key: "days-{days}",
                                    r#type: "button",
                                    class: if *quiet_days.read() == days {
                                        "px-3 py-1 text-xs font-semibold rounded-full bg-primary text-primary-foreground cursor-pointer"
                                    } else {
                                        "px-3 py-1 text-xs font-medium rounded-full bg-muted text-muted-foreground hover:text-foreground cursor-pointer"
                                    },
                                    onclick: move |_| quiet_days.set(days),
                                    "{days}d+"
                                }
                            }
                        }

                        if selected_count > 0 && *HAS_SIGNER.read() {
                            div { class: "flex items-center gap-2 flex-wrap",
                                button {
                                    r#type: "button",
                                    disabled: *working.read(),
                                    class: "inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                                    onclick: handle_archive_to_private_list,
                                    LockIcon { class: "w-3.5 h-3.5".to_string() }
                                    if *working.read() {
                                        "Working..."
                                    } else {
                                        "Archive {selected_count} to Private List"
                                    }
                                }
                                button {
                                    r#type: "button",
                                    disabled: *working.read(),
                                    class: "inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-full text-xs font-semibold bg-destructive text-destructive-foreground hover:bg-destructive/90 disabled:opacity-50 cursor-pointer",
                                    onclick: move |_| show_unfollow_confirm.set(true),
                                    "Unfollow {selected_count}"
                                }
                            }
                        }
                    }

                    if *loading.read() {
                        div { class: "py-14 flex flex-col items-center gap-3 text-muted-foreground text-sm",
                            div { class: "w-7 h-7 border-2 border-primary border-t-transparent rounded-full animate-spin" }
                            "Scanning contacts for recent activity..."
                        }
                    } else if let Some(ref err) = *error.read() {
                        div { class: "p-4 rounded-xl border border-destructive/30 bg-destructive/5 text-destructive text-sm",
                            "{err}"
                        }
                    } else if candidates.read().is_empty() {
                        div { class: "text-center py-14 rounded-2xl border border-dashed border-border space-y-2 text-muted-foreground",
                            UsersIcon { class: "w-10 h-10 mx-auto opacity-30".to_string() }
                            p { class: "text-sm font-medium text-foreground", "Everyone you follow has been active!" }
                        }
                    } else {
                        p { class: "text-xs text-muted-foreground",
                            "Found {candidates.read().len()} account(s) with no public notes in the selected window."
                        }
                        div { class: "divide-y divide-border rounded-xl border border-border bg-card overflow-hidden",
                            for cand in candidates.read().iter() {
                                QuietFollowRow {
                                    key: "{cand.pubkey}",
                                    candidate: cand.clone(),
                                    checked: selected.read().contains(&cand.pubkey),
                                    on_toggle: move |pk: String| {
                                        let mut next = selected.peek().clone();
                                        if !next.remove(&pk) {
                                            next.insert(pk);
                                        }
                                        selected.set(next);
                                    },
                                }
                            }
                        }
                    }
                }
            }
            if *show_unfollow_confirm.read() {
                ConfirmModal {
                    title: format!("Unfollow {selected_count} account(s)?"),
                    message: "Selected accounts will be removed from your follow list (kind:3). All other follows, relay hints, and petnames will be preserved.".to_string(),
                    confirm_text: Some(format!("Unfollow {selected_count}")),
                    cancel_text: Some("Cancel".to_string()),
                    on_confirm: execute_batch_unfollow,
                    on_cancel: move |_| show_unfollow_confirm.set(false),
                }
            }
        }
    }
}

#[component]
fn QuietFollowRow(
    candidate: QuietFollowCandidate,
    checked: bool,
    on_toggle: EventHandler<String>,
) -> Element {
    let meta = use_author_metadata(candidate.pubkey.clone());
    let name = meta
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| format_npub_short(&candidate.pubkey));
    let pic = meta.read().as_ref().and_then(|m| m.picture.clone());
    let pk = candidate.pubkey.clone();

    rsx! {
        div { class: "p-3.5 flex items-center gap-3 hover:bg-accent/40 transition",
            input {
                r#type: "checkbox",
                checked,
                class: "rounded border-border cursor-pointer",
                onchange: move |_| on_toggle.call(pk.clone()),
            }
            div { class: "flex-1 min-w-0",
                AuthorHeader {
                    pubkey: candidate.pubkey.clone(),
                    name,
                    picture: pic,
                    subtitle: Some(rsx! {
                        span { class: "text-xs text-muted-foreground",
                            if candidate.is_vanished {
                                "Account requested vanish (NIP-62)"
                            } else {
                                "No recent public notes found"
                            }
                        }
                    }),
                }
            }
            if candidate.is_vanished {
                span { class: "px-2 py-0.5 rounded-full text-[10px] font-semibold bg-destructive/10 text-destructive shrink-0",
                    "Vanished"
                }
            }
        }
    }
}
