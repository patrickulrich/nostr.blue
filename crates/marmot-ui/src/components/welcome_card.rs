//! Pending Marmot Welcome invitation card with Web of Trust badge, PQ/Rejoin
//! badges, and explicit Accept / Decline controls (zero auto-load of external
//! media or link previews prior to acceptance).

use dioxus::prelude::*;
use nostrblue_core::lifecycle::{
    MarmotAcceptWelcomeOutcome, PendingMarmotWelcome, marmot_ui_port,
};
use nostrblue_core::stores::{media::blossom_store, profiles, social::wot_store};
use nostrblue_icons::{AlertTriangleIcon, CheckIcon, ShieldIcon, SpinnerIcon, XIcon};
use nostrblue_protocol::format::truncate_pubkey;
use nostrblue_shared_ui::components::UserAvatar;
use nostrblue_ui::toast::{ToastOptions, consume_toast};

use super::message_index::untrusted_ratchet_tree_hosts;

#[component]
pub fn WelcomeInviteCard(
    welcome: PendingMarmotWelcome,
    #[props(default)] on_accepted: Option<EventHandler<String>>,
) -> Element {
    let toast = consume_toast();
    let mut busy = use_signal(|| false);
    let mut consent_untrusted_hosts = use_signal(|| false);
    let mut last_welcome_id = use_signal(|| welcome.wrap_event_id.clone());

    let current_wid = welcome.wrap_event_id.clone();
    use_effect(use_reactive(&current_wid, move |wid| {
        if *last_welcome_id.peek() != wid {
            last_welcome_id.set(wid);
            consent_untrusted_hosts.set(false);
        }
    }));

    let mut trusted_servers = blossom_store::get_servers();
    if !trusted_servers
        .iter()
        .any(|s| s.eq_ignore_ascii_case(blossom_store::DEFAULT_SERVER))
    {
        trusted_servers.push(blossom_store::DEFAULT_SERVER.to_string());
    }
    // W2-P1-12: Auto-trust predecessor Blossom endpoints strictly for verified
    // `ReInit` Welcomes whose local predecessor is already accepted — NEVER
    // trust claimed group Blossom endpoints for unverified Rejoin Welcomes.
    for ep in &welcome.reinit_predecessor_blossom_endpoints {
        if !ep.trim().is_empty() && !trusted_servers.iter().any(|s| s.eq_ignore_ascii_case(ep)) {
            trusted_servers.push(ep.clone());
        }
    }
    let untrusted_hosts = if welcome.requires_ratchet_tree_fetch {
        untrusted_ratchet_tree_hosts(&welcome.info.ratchet_tree_urls, &trusted_servers)
    } else {
        Vec::new()
    };
    let needs_host_consent = !untrusted_hosts.is_empty();
    let untrusted_hosts_label = untrusted_hosts.join(", ");
    let has_host_consent = *consent_untrusted_hosts.read();
    let accept_blocked_by_consent = needs_host_consent && !has_host_consent;

    let sender_pk = welcome.sender_pubkey_hex.clone();
    let inviter_profile = (!sender_pk.is_empty()).then(|| profiles::get_cached_profile_tracked(&sender_pk)).flatten();
    let inviter_name = inviter_profile
        .as_ref()
        .map(|p| p.get_display_name())
        .unwrap_or_else(|| {
            if sender_pk.is_empty() {
                "Unknown inviter".to_string()
            } else {
                truncate_pubkey(&sender_pk)
            }
        });
    let inviter_trusted = !sender_pk.is_empty() && wot_store::is_known_or_trusted(&sender_pk);

    let title = if welcome.group_name.trim().is_empty() {
        "Encrypted Group Invitation".to_string()
    } else {
        welcome.group_name.clone()
    };

    let wid_accept = welcome.wrap_event_id.clone();
    let wid_decline = welcome.wrap_event_id.clone();
    let is_busy = *busy.read();

    rsx! {
        div { class: "rounded-2xl border border-border bg-card p-3.5 space-y-3 shadow-xs",
            div { class: "flex items-start gap-3",
                // Zero-fetch privacy wall: never trigger remote HTTP avatar
                // loads prior to explicit invitation acceptance.
                UserAvatar {
                    picture: None,
                    name: inviter_name.clone(),
                    class: "w-10 h-10 rounded-full shrink-0".to_string(),
                    disc_class: "bg-emerald-500/15 border border-emerald-500/30 text-emerald-600 dark:text-emerald-400 font-bold".to_string(),
                    author_pubkey: None,
                }
                div { class: "min-w-0 flex-1 space-y-1",
                    div { class: "flex items-center gap-1.5 flex-wrap",
                        span { class: "text-sm font-semibold text-foreground truncate", "{title}" }
                        if welcome.is_rejoin {
                            span { class: "px-1.5 py-0.5 rounded-full bg-amber-500/12 text-amber-600 dark:text-amber-400 text-[10px] font-semibold",
                                "Rejoin"
                            }
                        }
                    }
                    div { class: "flex items-center gap-1.5 flex-wrap text-xs text-muted-foreground",
                        span { "Invited by {inviter_name}" }
                        if inviter_trusted {
                            span { class: "inline-flex items-center gap-1 px-1.5 py-0.5 rounded-full bg-emerald-500/10 text-emerald-600 dark:text-emerald-400 text-[10px] font-medium",
                                ShieldIcon { class: "w-3 h-3".to_string() }
                                "Trusted (WoT)"
                            }
                        } else {
                            span { class: "inline-flex items-center gap-1 px-1.5 py-0.5 rounded-full bg-amber-500/10 text-amber-600 dark:text-amber-400 text-[10px] font-medium",
                                "Outside WoT"
                            }
                        }
                    }
                    if !welcome.info.group_description.trim().is_empty() {
                        p { class: "text-xs text-muted-foreground line-clamp-2",
                            "{welcome.info.group_description}"
                        }
                    }
                    p { class: "text-[11px] text-muted-foreground",
                        "Media and link previews stay blocked until you accept this invitation."
                    }
                }
            }
            if needs_host_consent {
                div { class: "rounded-xl border border-amber-500/35 bg-amber-500/10 p-2.5 space-y-2",
                    div { class: "flex items-start gap-2 text-xs text-amber-700 dark:text-amber-300",
                        AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                        p { class: "leading-snug",
                            "Joining this group requires downloading its encrypted key tree from an untrusted server: "
                            span { class: "font-mono font-semibold", "{untrusted_hosts_label}" }
                            ". Connecting reveals your IP address to that host."
                        }
                    }
                    label { class: "flex items-start gap-2 text-[11px] text-foreground cursor-pointer select-none",
                        input {
                            r#type: "checkbox",
                            checked: has_host_consent,
                            class: "mt-0.5 rounded border-border accent-primary cursor-pointer",
                            onchange: move |e| consent_untrusted_hosts.set(e.checked()),
                        }
                        span { "I trust fetching the external key tree from the server(s) above" }
                    }
                }
            }
            div { class: "flex items-center gap-2 pt-0.5",
                button {
                    r#type: "button",
                    disabled: is_busy || accept_blocked_by_consent,
                    class: "flex-1 inline-flex items-center justify-center gap-1.5 px-3 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:opacity-90 disabled:opacity-50 transition cursor-pointer",
                    onclick: move |_| {
                        if *busy.peek() || (needs_host_consent && !*consent_untrusted_hosts.peek()) {
                            return;
                        }
                        let wid = wid_accept.clone();
                        let consented = *consent_untrusted_hosts.peek();
                        let toast = toast;
                        busy.set(true);
                        spawn(async move {
                            let Some(port) = marmot_ui_port() else {
                                busy.set(false);
                                return;
                            };
                            match port.accept_welcome(wid, consented).await {
                                Ok(MarmotAcceptWelcomeOutcome::Joined(summary)) => {
                                    toast.success(
                                        format!("Joined {}", if summary.name.is_empty() { "encrypted chat" } else { &summary.name }),
                                        ToastOptions::new(),
                                    );
                                    if let Some(cb) = on_accepted {
                                        cb.call(summary.mls_group_id_hex);
                                    }
                                }
                                Ok(MarmotAcceptWelcomeOutcome::RejoinOfferCreated { .. }) => {
                                    toast.info(
                                        "Verified rejoin offer for an active group — tap Accept again to confirm replacing your local branch."
                                            .to_string(),
                                        ToastOptions::new(),
                                    );
                                }
                                Err(e) => {
                                    toast.error(format!("Accept failed: {e}"), ToastOptions::new());
                                }
                            }
                            busy.set(false);
                        });
                    },
                    if is_busy {
                        SpinnerIcon { class: "w-3.5 h-3.5 animate-spin".to_string() }
                        span { "Joining…" }
                    } else {
                        CheckIcon { class: "w-3.5 h-3.5".to_string() }
                        span { "Accept" }
                    }
                }
                button {
                    r#type: "button",
                    disabled: is_busy,
                    class: "inline-flex items-center justify-center gap-1 px-3 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-muted-foreground hover:text-foreground disabled:opacity-50 transition cursor-pointer",
                    onclick: move |_| {
                        if *busy.peek() {
                            return;
                        }
                        let wid = wid_decline.clone();
                        let toast = toast;
                        busy.set(true);
                        spawn(async move {
                            let Some(port) = marmot_ui_port() else {
                                busy.set(false);
                                return;
                            };
                            match port.dismiss_welcome(wid).await {
                                Ok(()) => {
                                    toast.info("Invitation dismissed".to_string(), ToastOptions::new());
                                }
                                Err(e) => {
                                    toast.error(format!("Dismiss failed: {e}"), ToastOptions::new());
                                }
                            }
                            busy.set(false);
                        });
                    },
                    XIcon { class: "w-3.5 h-3.5".to_string() }
                    span { "Decline" }
                }
            }
        }
    }
}
