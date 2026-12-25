//! Standalone NIP-29 Group Creation Studio (`/groups/new?:relay&:parent`).
//!
//! Runs the full creation pipeline:
//! `kind:9007` (create) → `kind:9002` (metadata + visibility + optional subgroup `parent`) →
//! `kind:10009` (`add_group_to_user_list`), then navigates into the new group.

use crate::components::composer::{ComposerCard, ComposerField, ComposerShell, ComposerWidth};
use crate::components::icons::GlobeIcon;
use crate::components::ArticleCoverUploader;
use crate::hooks::{calculate_multi_hash, use_unsaved_changes};
use crate::routes::Route;
use crate::stores::create_menu_store::CreateAction;
use crate::stores::relay::nip11_info;
use crate::stores::social::group_store::{
    create_group_full, encode_relay_url, RECOMMENDED_GROUP_RELAYS, USER_GROUP_RELAYS,
};
use dioxus::prelude::*;
use std::collections::HashSet;

#[component]
pub fn GroupNew(relay: Option<String>, parent: Option<String>) -> Element {
    let nav = use_navigator();
    let mut relay_url = use_signal(move || {
        relay
            .filter(|r| !r.trim().is_empty())
            .unwrap_or_else(|| RECOMMENDED_GROUP_RELAYS[0].to_string())
    });
    let mut name = use_signal(String::new);
    let mut custom_id = use_signal(String::new);
    let mut about = use_signal(String::new);
    let picture = use_signal(String::new);
    let banner = use_signal(String::new);
    let mut parent_id = use_signal(move || parent.unwrap_or_default());
    let is_private = use_signal(|| false);
    let is_closed = use_signal(|| false);
    let is_restricted = use_signal(|| false);
    let is_hidden = use_signal(|| false);
    let mut creating = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);

    let content_hash = use_memo(move || {
        calculate_multi_hash(&[
            &relay_url.read(),
            &name.read(),
            &custom_id.read(),
            &about.read(),
            &picture.read(),
            &banner.read(),
            &parent_id.read(),
        ])
    });
    let unsaved = use_unsaved_changes(content_hash);

    let saved_relays = USER_GROUP_RELAYS.read().clone();
    let mut relay_presets: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    for r in saved_relays
        .iter()
        .map(String::as_str)
        .chain(RECOMMENDED_GROUP_RELAYS.iter().copied())
    {
        if seen.insert(r.trim_end_matches('/').to_ascii_lowercase()) {
            relay_presets.push(r.to_string());
        }
    }

    let selected_relay_now = relay_url.read().clone();
    let supports_subgroups = nip11_info::supports_nip29_subgroups(&selected_relay_now);

    let handle_submit = use_callback(move |_: ()| {
        if *creating.peek() {
            return;
        }
        let r = relay_url.peek().trim().to_string();
        let n = name.peek().trim().to_string();
        let cid = custom_id.peek().trim().to_string();
        let a = about.peek().trim().to_string();
        let p = picture.peek().trim().to_string();
        let b = banner.peek().trim().to_string();
        let par = parent_id.peek().trim().to_string();
        let priv_v = *is_private.peek();
        let closed_v = *is_closed.peek();
        let rest_v = *is_restricted.peek();
        let hid_v = *is_hidden.peek();

        if !r.starts_with("wss://") && !r.starts_with("ws://") {
            error.set(Some("Host relay must be a valid wss:// URL".to_string()));
            return;
        }
        if n.is_empty() {
            error.set(Some("Group name is required".to_string()));
            return;
        }

        creating.set(true);
        error.set(None);

        spawn(async move {
            match create_group_full(
                &r,
                (!cid.is_empty()).then_some(cid.as_str()),
                &n,
                (!a.is_empty()).then_some(a.as_str()),
                (!p.is_empty()).then_some(p.as_str()),
                (!b.is_empty()).then_some(b.as_str()),
                priv_v,
                closed_v,
                rest_v,
                hid_v,
                (!par.is_empty()).then_some(par.as_str()),
            )
            .await
            {
                Ok(group_id) => {
                    unsaved.mark_saved(*content_hash.peek());
                    let encoded_relay = encode_relay_url(&r);
                    nav.push(Route::GroupDetail {
                        encoded_relay,
                        group_id,
                        invite: None,
                    });
                }
                Err(err) => {
                    error.set(Some(format!("Relay rejected group creation: {err}")));
                    creating.set(false);
                }
            }
        });
    });

    let can_submit = !*creating.read()
        && !name.read().trim().is_empty()
        && (relay_url.read().trim().starts_with("wss://")
            || relay_url.read().trim().starts_with("ws://"));

    rsx! {
        ComposerShell {
            action: Some(CreateAction::Group),
            title: "New NIP-29 Group".to_string(),
            subtitle: Some("Relay-hosted moderated room (Kind 9007 + 9002)".to_string()),
            width: ComposerWidth::Compact,
            back_route: Some(Route::Groups {}),
            submit_label: "Create Group".to_string(),
            submitting_label: "Creating…".to_string(),
            can_submit,
            is_submitting: *creating.read(),
            on_submit: handle_submit,
            error: error.read().clone(),
            on_dismiss_error: move |_| error.set(None),
            has_unsaved_changes: *unsaved.is_dirty.read(),

            ComposerCard {
                title: Some("Host Relay".to_string()),
                ComposerField {
                    label: "NIP-29 Relay URL".to_string(),
                    required: true,
                    helper: Some("This relay hosts group membership, roles, and moderation.".to_string()),
                    div { class: "space-y-2",
                        input {
                            r#type: "url",
                            class: "w-full px-3.5 py-2.5 text-sm font-mono rounded-xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                            placeholder: "wss://groups.example.com",
                            value: "{relay_url}",
                            disabled: *creating.read(),
                            oninput: move |e| relay_url.set(e.value()),
                        }
                        div { class: "flex flex-wrap gap-1.5",
                            for preset in relay_presets {
                                {
                                    let p_val = preset.clone();
                                    let active = relay_url.read().trim() == preset;
                                    let short = preset
                                        .trim_start_matches("wss://")
                                        .trim_start_matches("ws://")
                                        .trim_end_matches('/')
                                        .to_string();
                                    rsx! {
                                        button {
                                            key: "preset-{preset}",
                                            r#type: "button",
                                            class: if active {
                                                "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-xs font-medium bg-blue-500/15 text-blue-600 dark:text-blue-400 border border-blue-500/40 cursor-pointer"
                                            } else {
                                                "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-xs font-medium bg-muted/60 text-muted-foreground hover:text-foreground border border-border/60 cursor-pointer"
                                            },
                                            onclick: move |_| {
                                                nip11_info::ensure_nip11_for(vec![p_val.clone()]);
                                                relay_url.set(p_val.clone());
                                            },
                                            GlobeIcon { class: "w-3 h-3".to_string() }
                                            span { "{short}" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            ComposerCard {
                title: Some("Group Identity".to_string()),
                ComposerField { label: "Group Name".to_string(), required: true,
                    input {
                        r#type: "text",
                        class: "w-full px-3.5 py-2.5 text-sm rounded-xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                        placeholder: "e.g. Nostr Protocol Builders",
                        value: "{name}",
                        disabled: *creating.read(),
                        oninput: move |e| name.set(e.value()),
                    }
                }
                ComposerField { label: "Description".to_string(),
                    textarea {
                        rows: "3",
                        class: "w-full px-3.5 py-2.5 text-sm rounded-xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/50 resize-y",
                        placeholder: "What brings this group together?",
                        value: "{about}",
                        disabled: *creating.read(),
                        oninput: move |e| about.set(e.value()),
                    }
                }
                div { class: "grid sm:grid-cols-2 gap-3",
                    ArticleCoverUploader {
                        cover_url: picture,
                        label: "Group Avatar".to_string(),
                        show_url_input: true,
                    }
                    ArticleCoverUploader {
                        cover_url: banner,
                        label: "Cover Banner".to_string(),
                        show_url_input: true,
                    }
                }
            }

            ComposerCard {
                title: Some("Access Policy & Advanced".to_string()),
                div { class: "grid sm:grid-cols-2 gap-2.5",
                    ToggleCard {
                        label: "Private",
                        desc: "Only members can read messages",
                        active: is_private,
                    }
                    ToggleCard {
                        label: "Invite Only (Closed)",
                        desc: "Require admin approval or invite code",
                        active: is_closed,
                    }
                    ToggleCard {
                        label: "Restricted Writes",
                        desc: "Only approved members may post",
                        active: is_restricted,
                    }
                    ToggleCard {
                        label: "Hidden",
                        desc: "Omit from public relay directory",
                        active: is_hidden,
                    }
                }

                ComposerField {
                    label: "Custom Group ID (optional)".to_string(),
                    helper: Some("Leave empty to generate a random ID automatically.".to_string()),
                    input {
                        r#type: "text",
                        class: "w-full px-3.5 py-2 text-xs font-mono rounded-xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                        placeholder: "e.g. nostr-devs",
                        value: "{custom_id}",
                        disabled: *creating.read(),
                        oninput: move |e| custom_id.set(e.value()),
                    }
                }

                ComposerField {
                    label: "Parent Group ID (Subgroup, optional)".to_string(),
                    helper: Some(if supports_subgroups {
                        "This relay advertises NIP-29 subgroup support.".to_string()
                    } else {
                        "Nest this room under a parent group on the same relay (if supported).".to_string()
                    }),
                    input {
                        r#type: "text",
                        class: "w-full px-3.5 py-2 text-xs font-mono rounded-xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                        placeholder: "Optional parent group ID",
                        value: "{parent_id}",
                        disabled: *creating.read(),
                        oninput: move |e| parent_id.set(e.value()),
                    }
                }
            }
        }
    }
}

#[component]
fn ToggleCard(label: &'static str, desc: &'static str, mut active: Signal<bool>) -> Element {
    let on = *active.read();
    rsx! {
        button {
            r#type: "button",
            class: if on {
                "text-left p-3 rounded-xl border border-blue-500/40 bg-blue-500/8 transition cursor-pointer"
            } else {
                "text-left p-3 rounded-xl border border-border/60 bg-background hover:bg-accent/40 transition cursor-pointer"
            },
            onclick: move |_| active.toggle(),
            div { class: "flex items-center justify-between gap-2",
                span { class: "text-xs font-semibold text-foreground", "{label}" }
                span {
                    class: if on {
                        "px-2 py-0.5 rounded-full text-[10px] font-semibold bg-blue-500 text-white"
                    } else {
                        "px-2 py-0.5 rounded-full text-[10px] font-semibold bg-muted text-muted-foreground"
                    },
                    if on { "On" } else { "Off" }
                }
            }
            p { class: "text-[11px] text-muted-foreground mt-1", "{desc}" }
        }
    }
}
