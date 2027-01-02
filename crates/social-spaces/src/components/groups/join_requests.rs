//! Pending NIP-29 Join Requests (`kind:9021`) queue for group admins.

use crate::components::icons::{CheckIcon, XIcon};
use crate::components::UserAvatar;
use crate::hooks::use_author_metadata;
use crate::stores::profiles;
use crate::stores::social::group_store::{
    add_user_to_group, ensure_plain_join_preserves_admin_roles, fetch_join_requests,
    get_cached_admins, ignore_join_request, JoinRequest,
};
use crate::utils::nips::nip19_urls::profile_route_id;
use crate::utils::{is_valid_http_url, time, truncate_pubkey};
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::time::Duration;

#[component]
pub fn GroupJoinRequests(relay_url: String, group_id: String) -> Element {
    let mut requests = use_signal(Vec::<JoinRequest>::new);
    let mut loading = use_signal(|| true);

    use_effect(use_reactive((&relay_url, &group_id), move |(relay, gid)| {
        spawn(async move {
            loading.set(true);
            match fetch_join_requests(&relay, &gid).await {
                Ok(reqs) => requests.set(reqs),
                Err(e) => log::warn!("Failed to fetch join requests: {e}"),
            }
            loading.set(false);
        });
    }));

    rsx! {
        div { class: "space-y-2.5",
            if *loading.read() {
                p { class: "text-xs text-muted-foreground", "Loading join requests…" }
            } else if requests.read().is_empty() {
                p { class: "text-xs text-muted-foreground", "No pending join requests." }
            } else {
                for req in requests.read().iter() {
                    JoinRequestRow {
                        key: "{req.id}",
                        req: req.clone(),
                        relay_url: relay_url.clone(),
                        group_id: group_id.clone(),
                        on_resolved: move |rid: String| {
                            requests.write().retain(|r| r.id != rid);
                        },
                    }
                }
            }
        }
    }
}

#[component]
fn JoinRequestRow(
    req: JoinRequest,
    relay_url: String,
    group_id: String,
    on_resolved: EventHandler<String>,
) -> Element {
    let toast = consume_toast();
    let mut busy = use_signal(|| false);
    let profile = use_author_metadata(req.author.clone());
    let name = profile
        .read()
        .as_ref()
        .and_then(profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&req.author));
    let pic = profile
        .read()
        .as_ref()
        .and_then(|m| m.picture.clone())
        .filter(|u| is_valid_http_url(u));
    let ts = time::format_time_ago(req.created_at);

    let rid_approve = req.id.clone();
    let rid_ignore = req.id.clone();
    let author_approve = req.author.clone();
    let relay_approve = relay_url.clone();
    let gid_approve = group_id.clone();

    rsx! {
        div { class: "flex items-start justify-between gap-3 p-3 rounded-xl bg-muted/40 border border-border/60",
            div { class: "flex items-start gap-2.5 min-w-0 flex-1",
                Link {
                    to: crate::route_paths::address(&(profile_route_id(&req.author))),
                    class: "shrink-0",
                    UserAvatar {
                        picture: pic,
                        name: name.clone(),
                        class: "w-8 h-8 rounded-full overflow-hidden".to_string(),
                        disc_class: "bg-primary/15 text-primary text-xs font-semibold".to_string(),
                        alt: name.clone(),
                    }
                }
                div { class: "min-w-0 flex-1 space-y-1",
                    div { class: "flex items-center gap-1.5 flex-wrap",
                        Link {
                            to: crate::route_paths::address(&(profile_route_id(&req.author))),
                            class: "text-xs font-semibold text-foreground hover:underline truncate",
                            "{name}"
                        }
                        span { class: "text-[11px] text-muted-foreground", "{ts}" }
                        if let Some(ref code) = req.invite_code {
                            span { class: "px-1.5 py-0.5 rounded bg-blue-500/12 text-blue-600 dark:text-blue-400 text-[10px] font-mono",
                                "code: {code}"
                            }
                        }
                    }
                    if !req.content.trim().is_empty() {
                        p { class: "text-xs text-muted-foreground", "{req.content}" }
                    }
                }
            }

            div { class: "flex items-center gap-1.5 shrink-0",
                button {
                    r#type: "button",
                    disabled: *busy.read(),
                    class: "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-lg bg-emerald-500/15 hover:bg-emerald-500/25 text-emerald-600 dark:text-emerald-400 text-xs font-medium transition cursor-pointer disabled:opacity-50",
                    onclick: move |_| {
                        let r = relay_approve.clone();
                        let g = gid_approve.clone();
                        let pk = author_approve.clone();
                        let rid = rid_approve.clone();
                        let toast_c = toast;
                        busy.set(true);
                        spawn(async move {
                            let admins = get_cached_admins(&r, &g);
                            if let Err(err) = ensure_plain_join_preserves_admin_roles(&admins, &pk) {
                                toast_c.error(
                                    err,
                                    ToastOptions::new().duration(Duration::from_secs(4)),
                                );
                                busy.set(false);
                                return;
                            }
                            match add_user_to_group(&r, &g, &pk, Vec::new()).await {
                                Ok(_) => {
                                    ignore_join_request(&r, &g, &rid);
                                    on_resolved.call(rid);
                                    toast_c.success(
                                        "Member approved".to_string(),
                                        ToastOptions::new().duration(Duration::from_secs(2)),
                                    );
                                }
                                Err(err) => toast_c.error(
                                    err,
                                    ToastOptions::new().duration(Duration::from_secs(3)),
                                ),
                            }
                            busy.set(false);
                        });
                    },
                    CheckIcon { class: "w-3.5 h-3.5".to_string() }
                    span { "Approve" }
                }
                button {
                    r#type: "button",
                    disabled: *busy.read(),
                    aria_label: "Ignore request",
                    class: "p-1.5 rounded-lg bg-muted hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer disabled:opacity-50",
                    onclick: move |_| {
                        ignore_join_request(&relay_url, &group_id, &rid_ignore);
                        on_resolved.call(rid_ignore.clone());
                    },
                    XIcon { class: "w-3.5 h-3.5".to_string() }
                }
            }
        }
    }
}
