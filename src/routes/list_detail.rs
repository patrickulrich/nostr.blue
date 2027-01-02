//! List Detail Page (`/lists/:identifier`)
//!
//! Collision-free resolution across:
//! - `private:<uuid>` (NBIP-04 Stealth `kind 30078`)
//! - `naddr1...` (NIP-19 addressable coordinate)
//! - `<kind>:<d_tag>` (explicit kind+identifier)
//! - Legacy bare `<d_tag>`
//!
//! Supports Public vs Private item sections, 1-click Move Public ↔ Private,
//! inline item addition serialized by `ListEditLocks`, `DeletedItemsBanner` with
//! 1-click prune, and spec-compliant NIP-09 deletion.
use crate::components::icons::{
    AlertTriangleIcon, ArrowLeftIcon, CopyIcon, EyeOffIcon, GlobeIcon, LockIcon, PlusIcon,
    TrashBinIcon, XIcon,
};
use crate::components::{AuthorHeader, ConfirmModal, PublishQueueIndicator};
use crate::hooks::{use_author_metadata, use_stale_guard};
use crate::platform::clipboard::copy_to_clipboard;
use crate::routes::Route;
use crate::stores::nostr_client::{self, HAS_SIGNER};
use crate::stores::social::lists_store::{
    delete_list_event, detect_deleted_items, mutate_list_tags, resolve_list_by_identifier,
    DecryptState, DeletedListItem, ParsedList,
};
use crate::utils::format::format_npub_short;
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostr::key::PublicKey;
use nostr::nips::nip19::{FromBech32, Nip19};
use nostrblue_protocol::hidden_words::normalize_muted_word;
use nostrblue_protocol::list_kinds::{
    list_kind_spec, INTEREST_LIST, INTEREST_SET, KIND_MUTE_SET, NAMED_PEOPLE, NAMED_RELAYS,
};
use std::time::Duration;

#[component]
pub fn ListDetail(identifier: String) -> Element {
    let navigator = use_navigator();
    let toast = consume_toast();
    let mut list = use_signal(|| None::<ParsedList>);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);

    let mut new_item_input = use_signal(String::new);
    let mut add_as_private = use_signal(|| false);
    let mut mutating = use_signal(|| false);
    let mut show_delete_confirm = use_signal(|| false);
    let mut deleting = use_signal(|| false);
    let guard = use_stale_guard();

    use_effect(use_reactive(&identifier, move |id_val| {
        if !*nostr_client::CLIENT_INITIALIZED.read() {
            return;
        }
        let stamp = guard.bump();
        loading.set(true);
        error.set(None);
        spawn(async move {
            match resolve_list_by_identifier(&id_val).await {
                Ok(found) => {
                    if !guard.is_stale(stamp) {
                        if let Some(ref l) = found {
                            add_as_private.set(
                                l.is_private_only()
                                    || (!l.is_public_only() && l.has_private_items()),
                            );
                        }
                        list.set(found);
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
    }));

    let current_pubkey = crate::stores::auth_store::get_pubkey();
    let is_owner = list
        .read()
        .as_ref()
        .is_some_and(|l| current_pubkey.as_deref() == Some(l.pubkey.as_str()));

    let deleted_items: Vec<DeletedListItem> = list
        .read()
        .as_ref()
        .map(detect_deleted_items)
        .unwrap_or_default();

    let handle_add_item = move |_| {
        let Some(cur) = list.read().clone() else {
            return;
        };
        let raw = new_item_input.read().trim().to_string();
        if raw.is_empty() || *mutating.read() || cur.is_close_friends() {
            return;
        }
        let tag_arr = match build_item_tag_for_kind(cur.logical_kind, &raw) {
            Ok(t) => t,
            Err(msg) => {
                toast.error(
                    "Invalid entry".to_string(),
                    ToastOptions::new()
                        .description(msg)
                        .duration(Duration::from_secs(3))
                        .permanent(false),
                );
                return;
            }
        };
        let force_private = if cur.is_private_only() {
            true
        } else if cur.is_public_only() {
            false
        } else {
            *add_as_private.read()
        };
        mutating.set(true);
        let toast_api = toast;
        spawn(async move {
            match mutate_list_tags(&cur, |pub_tags, priv_tags| {
                let target_vec = if force_private { priv_tags } else { pub_tags };
                if !target_vec.iter().any(|existing| existing == &tag_arr) {
                    target_vec.push(tag_arr);
                }
            })
            .await
            {
                Ok(updated) => {
                    new_item_input.set(String::new());
                    list.set(Some(updated));
                    toast_api.success(
                        "Item added".to_string(),
                        ToastOptions::new()
                            .description("List updated")
                            .duration(Duration::from_secs(2))
                            .permanent(false),
                    );
                }
                Err(e) => {
                    toast_api.error(
                        "Update failed".to_string(),
                        ToastOptions::new()
                            .description(e)
                            .duration(Duration::from_secs(3))
                            .permanent(false),
                    );
                }
            }
            mutating.set(false);
        });
    };

    let handle_prune_deleted = {
        let deleted_snapshot = deleted_items.clone();
        move |_| {
            let Some(cur) = list.read().clone() else {
                return;
            };
            if *mutating.read() {
                return;
            }
            let to_remove: std::collections::HashSet<(String, String)> = deleted_snapshot
                .iter()
                .map(|d| (d.tag_kind.clone(), d.value.clone()))
                .collect();
            mutating.set(true);
            let toast_api = toast;
            spawn(async move {
                let matches_del = |arr: &Vec<String>| {
                    arr.first()
                        .zip(arr.get(1))
                        .is_some_and(|(k, v)| to_remove.contains(&(k.clone(), v.clone())))
                };
                match mutate_list_tags(&cur, |pub_tags, priv_tags| {
                    pub_tags.retain(|t| !matches_del(t));
                    priv_tags.retain(|t| !matches_del(t));
                })
                .await
                {
                    Ok(updated) => {
                        list.set(Some(updated));
                        toast_api.success(
                            "List cleaned".to_string(),
                            ToastOptions::new()
                                .description("Removed deleted/vanished entries")
                                .duration(Duration::from_secs(2))
                                .permanent(false),
                        );
                    }
                    Err(e) => {
                        toast_api.error(
                            "Cleanup failed".to_string(),
                            ToastOptions::new()
                                .description(e)
                                .duration(Duration::from_secs(3))
                                .permanent(false),
                        );
                    }
                }
                mutating.set(false);
            });
        }
    };

    let handle_delete_list = move |_| {
        let Some(cur) = list.read().clone() else {
            return;
        };
        deleting.set(true);
        let nav = navigator;
        spawn(async move {
            match delete_list_event(&cur.raw_event).await {
                Ok(_) => {
                    nav.push(Route::Lists {});
                }
                Err(e) => {
                    log::error!("Failed to delete list: {}", e);
                    deleting.set(false);
                    show_delete_confirm.set(false);
                }
            }
        });
    };

    let can_edit = is_owner
        && *HAS_SIGNER.read()
        && list
            .read()
            .as_ref()
            .is_some_and(|l| !l.read_only && !l.is_close_friends());

    rsx! {
        div { class: "min-h-screen",
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top",
                div { class: "max-w-4xl mx-auto h-[52px] px-3 sm:px-5 flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2 min-w-0",
                        Link {
                            to: Route::Lists {},
                            class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition shrink-0",
                            ArrowLeftIcon { class: "w-4 h-4".to_string() }
                        }
                        if let Some(ref l) = *list.read() {
                            div { class: "flex items-center gap-2 min-w-0",
                                h1 { class: "text-base font-bold truncate", "{l.title}" }
                                if l.is_stealth {
                                    span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[10px] font-semibold bg-purple-500/15 text-purple-600 dark:text-purple-400 shrink-0",
                                        EyeOffIcon { class: "w-3 h-3".to_string() }
                                        "Stealth"
                                    }
                                } else if l.has_private_items() {
                                    span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[10px] font-semibold bg-amber-500/15 text-amber-600 dark:text-amber-400 shrink-0",
                                        LockIcon { class: "w-3 h-3".to_string() }
                                        "Private"
                                    }
                                }
                            }
                        } else {
                            h1 { class: "text-base font-bold", "List" }
                        }
                    }

                    div { class: "flex items-center gap-1.5 shrink-0",
                        PublishQueueIndicator {}
                        if let Some(ref l) = *list.read() {
                            if !l.is_stealth && !l.is_singleton() && !l.is_close_friends() {
                                {
                                    let share_id = l.route_identifier();
                                    let toast_api = toast;
                                    rsx! {
                                        button {
                                            r#type: "button",
                                            class: "p-2 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                                            title: "Copy list naddr",
                                            onclick: move |_| {
                                                let txt = share_id.clone();
                                                let t = toast_api;
                                                spawn(async move {
                                                    if copy_to_clipboard(&txt).await.is_ok() {
                                                        t.success("Copied".to_string(), ToastOptions::new().description("List address copied").duration(Duration::from_secs(2)).permanent(false));
                                                    }
                                                });
                                            },
                                            CopyIcon { class: "w-4 h-4".to_string() }
                                        }
                                    }
                                }
                            }
                            if is_owner
                                && !l.is_singleton()
                                && !l.is_close_friends()
                                && *HAS_SIGNER.read()
                            {
                                button {
                                    r#type: "button",
                                    class: "p-2 rounded-full hover:bg-destructive/10 text-destructive transition cursor-pointer",
                                    title: "Delete list",
                                    onclick: move |_| show_delete_confirm.set(true),
                                    TrashBinIcon { class: "w-4 h-4".to_string() }
                                }
                            }
                        }
                    }
                }
            }

            div { class: "max-w-4xl mx-auto px-3 sm:px-5 py-5 space-y-5",
                if *loading.read() {
                    div { class: "py-16 flex justify-center",
                        div { class: "w-7 h-7 border-2 border-primary border-t-transparent rounded-full animate-spin" }
                    }
                } else if let Some(ref err) = *error.read() {
                    div { class: "p-5 rounded-xl border border-destructive/30 bg-destructive/5 text-destructive text-sm",
                        "{err}"
                    }
                } else if let Some(ref cur) = *list.read() {
                    // Metadata summary
                    div { class: "space-y-1.5",
                        if !cur.description.is_empty() {
                            p { class: "text-sm text-muted-foreground", "{cur.description}" }
                        }
                        p { class: "text-xs text-muted-foreground",
                            {
                                let kind_name = list_kind_spec(cur.logical_kind).map(|s| s.name).unwrap_or("Custom List");
                                format!("{} · Kind {} · {} total item(s)", kind_name, cur.kind, cur.total_item_count())
                            }
                        }
                    }

                    // Reserved encrypted Close Friends list guard banner
                    if cur.is_close_friends() {
                        div { class: "p-3.5 rounded-xl border border-emerald-500/30 bg-emerald-500/10 text-emerald-700 dark:text-emerald-300 text-xs flex items-center gap-2",
                            LockIcon { class: "w-4 h-4 shrink-0".to_string() }
                            "Close Friends is an end-to-end encrypted private circle. To protect your privacy, editing and public toggles are disabled here—manage members from the dedicated Close Friends manager."
                        }
                    }

                    // Fail-closed decrypt / future-schema banner
                    if cur.read_only {
                        div { class: "p-3.5 rounded-xl border border-amber-500/30 bg-amber-500/10 text-amber-700 dark:text-amber-300 text-xs flex items-center gap-2",
                            LockIcon { class: "w-4 h-4 shrink-0".to_string() }
                            match &cur.decrypt_state {
                                DecryptState::Locked => "Private items are locked. Editing is disabled so existing encrypted entries are never overwritten.".to_string(),
                                DecryptState::Failed(msg) => format!("Could not decrypt private items ({msg}). Editing is disabled to protect your data."),
                                _ => "This list uses a newer schema version and is open read-only.".to_string(),
                            }
                        }
                    }

                    // DeletedItemsBanner
                    if !deleted_items.is_empty() && can_edit {
                        div { class: "p-3.5 rounded-xl border border-amber-500/30 bg-amber-500/10 flex flex-wrap items-center justify-between gap-3",
                            div { class: "flex items-center gap-2 text-xs text-amber-800 dark:text-amber-300",
                                AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                                span {
                                    {format!("{} item(s) in this list have been deleted or vanished.", deleted_items.len())}
                                }
                            }
                            button {
                                r#type: "button",
                                disabled: *mutating.read(),
                                class: "px-3 py-1 rounded-full text-xs font-semibold bg-amber-500 text-white hover:bg-amber-600 disabled:opacity-50 cursor-pointer",
                                onclick: handle_prune_deleted,
                                "Prune Deleted Items"
                            }
                        }
                    }

                    // Inline add-item composer
                    if can_edit {
                        div { class: "p-3.5 rounded-xl border border-border bg-card space-y-2.5",
                            div { class: "flex flex-col sm:flex-row gap-2",
                                input {
                                    class: "flex-1 px-3 py-2 text-sm rounded-lg border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                                    r#type: "text",
                                    placeholder: "{placeholder_for_kind(cur.logical_kind)}",
                                    value: "{new_item_input}",
                                    oninput: move |e| new_item_input.set(e.value()),
                                }
                                button {
                                    r#type: "button",
                                    disabled: *mutating.read() || new_item_input.read().trim().is_empty(),
                                    class: "inline-flex items-center justify-center gap-1.5 px-4 py-2 rounded-lg text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 cursor-pointer shrink-0",
                                    onclick: handle_add_item,
                                    PlusIcon { class: "w-3.5 h-3.5".to_string() }
                                    if *mutating.read() { "Saving..." } else { "Add Item" }
                                }
                            }
                            if cur.allows_privacy_toggle() {
                                label { class: "inline-flex items-center gap-2 text-xs text-muted-foreground cursor-pointer select-none",
                                    input {
                                        r#type: "checkbox",
                                        checked: *add_as_private.read(),
                                        onchange: move |e| add_as_private.set(e.checked()),
                                    }
                                    LockIcon { class: "w-3.5 h-3.5 text-primary".to_string() }
                                    "Encrypt this item privately (NIP-44)"
                                }
                            } else if cur.is_private_only() {
                                div { class: "inline-flex items-center gap-1.5 text-xs text-muted-foreground",
                                    LockIcon { class: "w-3.5 h-3.5 text-primary".to_string() }
                                    "Items in this list are always encrypted privately (NIP-44)"
                                }
                            } else if cur.is_public_only() {
                                div { class: "inline-flex items-center gap-1.5 text-xs text-muted-foreground",
                                    GlobeIcon { class: "w-3.5 h-3.5 text-primary".to_string() }
                                    "Items in this list are always public"
                                }
                            }
                        }
                    }

                    // Private Items section
                    if !cur.private_tags.is_empty() {
                        section { class: "space-y-2",
                            h2 { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground flex items-center gap-1.5",
                                LockIcon { class: "w-3.5 h-3.5 text-primary".to_string() }
                                "Encrypted Private Items ({cur.private_tags.len()})"
                            }
                            div { class: "divide-y divide-border rounded-xl border border-border bg-card overflow-hidden",
                                for (idx, tag) in cur.private_tags.iter().enumerate() {
                                    ListItemRow {
                                        key: "priv-{idx}",
                                        tag: tag.clone(),
                                        is_private: true,
                                        can_edit,
                                        can_toggle_privacy: cur.allows_privacy_toggle(),
                                        busy: *mutating.read(),
                                        on_remove: {
                                            let cur_clone = cur.clone();
                                            let target_tag = tag.clone();
                                            move |_| {
                                                let c = cur_clone.clone();
                                                let t = target_tag.clone();
                                                mutating.set(true);
                                                spawn(async move {
                                                    if let Ok(updated) = mutate_list_tags(&c, |_, priv_tags| {
                                                        if let Some(pos) = priv_tags.iter().position(|x| x == &t) {
                                                            priv_tags.remove(pos);
                                                        }
                                                    }).await {
                                                        list.set(Some(updated));
                                                    }
                                                    mutating.set(false);
                                                });
                                            }
                                        },
                                        on_toggle_privacy: {
                                            let cur_clone = cur.clone();
                                            let target_tag = tag.clone();
                                            let toast_api = toast;
                                            move |_| {
                                                let c = cur_clone.clone();
                                                if c.is_private_only() {
                                                    return;
                                                }
                                                let t = target_tag.clone();
                                                mutating.set(true);
                                                spawn(async move {
                                                    match mutate_list_tags(&c, |pub_tags, priv_tags| {
                                                        if let Some(pos) = priv_tags.iter().position(|x| x == &t) {
                                                            let moved = priv_tags.remove(pos);
                                                            if !pub_tags.contains(&moved) {
                                                                pub_tags.push(moved);
                                                            }
                                                        }
                                                    }).await {
                                                        Ok(updated) => list.set(Some(updated)),
                                                        Err(err) => {
                                                            toast_api.error(
                                                                "Privacy update blocked".to_string(),
                                                                ToastOptions::new()
                                                                    .description(err)
                                                                    .duration(Duration::from_secs(3))
                                                                    .permanent(false),
                                                            );
                                                        }
                                                    }
                                                    mutating.set(false);
                                                });
                                            }
                                        },
                                    }
                                }
                            }
                        }
                    }

                    // Public Items section
                    if !cur.public_tags.is_empty() {
                        section { class: "space-y-2",
                            h2 { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground flex items-center gap-1.5",
                                GlobeIcon { class: "w-3.5 h-3.5 text-primary".to_string() }
                                "Public Items ({cur.public_tags.len()})"
                            }
                            div { class: "divide-y divide-border rounded-xl border border-border bg-card overflow-hidden",
                                for (idx, tag) in cur.public_tags.iter().enumerate() {
                                    ListItemRow {
                                        key: "pub-{idx}",
                                        tag: tag.clone(),
                                        is_private: false,
                                        can_edit,
                                        can_toggle_privacy: cur.allows_privacy_toggle(),
                                        busy: *mutating.read(),
                                        on_remove: {
                                            let cur_clone = cur.clone();
                                            let target_tag = tag.clone();
                                            move |_| {
                                                let c = cur_clone.clone();
                                                let t = target_tag.clone();
                                                mutating.set(true);
                                                spawn(async move {
                                                    if let Ok(updated) = mutate_list_tags(&c, |pub_tags, _| {
                                                        if let Some(pos) = pub_tags.iter().position(|x| x == &t) {
                                                            pub_tags.remove(pos);
                                                        }
                                                    }).await {
                                                        list.set(Some(updated));
                                                    }
                                                    mutating.set(false);
                                                });
                                            }
                                        },
                                        on_toggle_privacy: {
                                            let cur_clone = cur.clone();
                                            let target_tag = tag.clone();
                                            let toast_api = toast;
                                            move |_| {
                                                let c = cur_clone.clone();
                                                if c.is_public_only() {
                                                    return;
                                                }
                                                let t = target_tag.clone();
                                                mutating.set(true);
                                                spawn(async move {
                                                    match mutate_list_tags(&c, |pub_tags, priv_tags| {
                                                        if let Some(pos) = pub_tags.iter().position(|x| x == &t) {
                                                            let moved = pub_tags.remove(pos);
                                                            if !priv_tags.contains(&moved) {
                                                                priv_tags.push(moved);
                                                            }
                                                        }
                                                    }).await {
                                                        Ok(updated) => list.set(Some(updated)),
                                                        Err(err) => {
                                                            toast_api.error(
                                                                "Privacy update blocked".to_string(),
                                                                ToastOptions::new()
                                                                    .description(err)
                                                                    .duration(Duration::from_secs(3))
                                                                    .permanent(false),
                                                            );
                                                        }
                                                    }
                                                    mutating.set(false);
                                                });
                                            }
                                        },
                                    }
                                }
                            }
                        }
                    }

                    if cur.public_tags.is_empty() && cur.private_tags.is_empty() && !cur.read_only {
                        div { class: "text-center py-12 rounded-2xl border border-dashed border-border text-sm text-muted-foreground",
                            "This list has no items yet. Add one above!"
                        }
                    }
                } else {
                    div { class: "text-center py-16 space-y-3 text-muted-foreground",
                        p { class: "text-base font-semibold text-foreground", "List not found" }
                        Link {
                            to: Route::Lists {},
                            class: "inline-block px-4 py-2 rounded-full text-xs font-semibold bg-primary text-primary-foreground",
                            "Back to Lists"
                        }
                    }
                }
            }
        }

        if *show_delete_confirm.read() {
            ConfirmModal {
                title: "Delete List?".to_string(),
                message: "This publishes a NIP-09 deletion referencing this list's coordinate, event ID, and kind.".to_string(),
                confirm_text: Some("Delete".to_string()),
                cancel_text: Some("Cancel".to_string()),
                busy: *deleting.read(),
                on_cancel: move |_| show_delete_confirm.set(false),
                on_confirm: handle_delete_list,
            }
        }
    }
}

#[component]
fn ListItemRow(
    tag: Vec<String>,
    is_private: bool,
    can_edit: bool,
    can_toggle_privacy: bool,
    busy: bool,
    on_remove: EventHandler<()>,
    on_toggle_privacy: EventHandler<()>,
) -> Element {
    let tag_kind = tag.first().cloned().unwrap_or_default();
    let tag_val = tag.get(1).cloned().unwrap_or_default();

    rsx! {
        div { class: "p-3 flex items-center justify-between gap-3 hover:bg-accent/30 transition",
            div { class: "flex-1 min-w-0",
                if tag_kind == "p" {
                    PersonTagPreview { pubkey: tag_val.clone() }
                } else if tag_kind == "t" {
                    Link {
                        to: Route::Hashtag { tag: tag_val.clone() },
                        class: "text-sm font-medium text-primary hover:underline",
                        "#{tag_val}"
                    }
                } else if tag_kind == "word" {
                    span { class: "text-sm font-mono bg-muted px-2 py-0.5 rounded", "{tag_val}" }
                } else if tag_kind == "relay" || tag_kind == "r" {
                    span { class: "text-sm font-mono truncate block", "{tag_val}" }
                } else {
                    div { class: "flex items-center gap-2 min-w-0",
                        span { class: "px-1.5 py-0.5 text-[10px] font-mono uppercase rounded bg-muted text-muted-foreground shrink-0",
                            "{tag_kind}"
                        }
                        span { class: "text-xs font-mono truncate text-foreground", "{tag_val}" }
                    }
                }
            }

            if can_edit {
                div { class: "flex items-center gap-1 shrink-0",
                    if can_toggle_privacy {
                        button {
                            r#type: "button",
                            disabled: busy,
                            class: "px-2 py-1 text-[11px] font-medium rounded-md border border-border hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer disabled:opacity-50",
                            title: if is_private { "Move to Public" } else { "Move to Private (NIP-44)" },
                            onclick: move |_| on_toggle_privacy.call(()),
                            if is_private { "Make Public" } else { "Make Private" }
                        }
                    }
                    button {
                        r#type: "button",
                        disabled: busy,
                        class: "p-1.5 rounded-md text-muted-foreground hover:text-destructive hover:bg-destructive/10 transition cursor-pointer disabled:opacity-50",
                        title: "Remove item",
                        onclick: move |_| on_remove.call(()),
                        XIcon { class: "w-3.5 h-3.5".to_string() }
                    }
                }
            }
        }
    }
}

#[component]
fn PersonTagPreview(pubkey: String) -> Element {
    let meta = use_author_metadata(pubkey.clone());
    let name = meta
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| format_npub_short(&pubkey));
    let pic = meta.read().as_ref().and_then(|m| m.picture.clone());
    rsx! {
        AuthorHeader {
            pubkey,
            name,
            picture: pic,
            avatar_class: "w-7 h-7 rounded-full".to_string(),
        }
    }
}

fn placeholder_for_kind(kind: u16) -> &'static str {
    match kind {
        NAMED_PEOPLE => "Paste npub1... or hex pubkey",
        INTEREST_LIST | INTEREST_SET => "Enter a hashtag (e.g., nostr, cooking)",
        NAMED_RELAYS | 10006 | 10007 | 10012 | 10013 | 10050 => "wss://relay.example.com",
        KIND_MUTE_SET => "Enter hidden word or phrase (min 3 chars)",
        _ => "Paste note1..., nevent1..., naddr1..., or URL",
    }
}

fn build_item_tag_for_kind(kind: u16, raw: &str) -> Result<Vec<String>, String> {
    let trimmed = raw.trim();
    match kind {
        NAMED_PEOPLE | 10020 | 10101 => {
            let pk = PublicKey::parse(trimmed).map_err(|_| "Enter a valid npub or hex pubkey")?;
            Ok(vec!["p".to_string(), pk.to_hex()])
        }
        INTEREST_LIST | INTEREST_SET => {
            let clean = trimmed.trim_start_matches('#').trim().to_lowercase();
            if clean.is_empty() {
                return Err("Enter a non-empty hashtag".to_string());
            }
            Ok(vec!["t".to_string(), clean])
        }
        NAMED_RELAYS | 10006 | 10007 | 10012 | 10013 | 10050 | 10102 => {
            if !trimmed.starts_with("wss://") && !trimmed.starts_with("ws://") {
                return Err("Relay URL must start with wss://".to_string());
            }
            Ok(vec!["relay".to_string(), trimmed.to_string()])
        }
        KIND_MUTE_SET => {
            let norm = normalize_muted_word(trimmed)
                .ok_or("Hidden words must be at least 3 characters long")?;
            Ok(vec!["word".to_string(), norm])
        }
        _ => {
            if trimmed.starts_with("naddr1") {
                let canon = nostrblue_protocol::pinboards::canonicalize_coordinate(trimmed)
                    .ok_or("Invalid naddr")?;
                return Ok(vec!["a".to_string(), canon]);
            }
            if let Ok(nip19) = Nip19::from_bech32(trimmed) {
                return match nip19 {
                    Nip19::EventId(id) => Ok(vec!["e".to_string(), id.to_hex()]),
                    Nip19::Event(ev) => Ok(vec!["e".to_string(), ev.event_id.to_hex()]),
                    Nip19::Pubkey(pk) => Ok(vec!["p".to_string(), pk.to_hex()]),
                    Nip19::Profile(p) => Ok(vec!["p".to_string(), p.public_key.to_hex()]),
                    Nip19::Coordinate(c) => Ok(vec![
                        "a".to_string(),
                        format!(
                            "{}:{}:{}",
                            c.coordinate.kind.as_u16(),
                            c.coordinate.public_key.to_hex(),
                            c.coordinate.identifier
                        ),
                    ]),
                    _ => Err("Unsupported NIP-19 identifier".to_string()),
                };
            }
            if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
                return Ok(vec!["r".to_string(), trimmed.to_string()]);
            }
            if trimmed.len() == 64 && trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
                return Ok(vec!["e".to_string(), trimmed.to_lowercase()]);
            }
            Ok(vec!["t".to_string(), trimmed.trim_start_matches('#').to_string()])
        }
    }
}
