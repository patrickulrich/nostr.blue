//! Pending Marmot Welcome invitation card with Web of Trust badge, PQ/Rejoin
//! badges, and explicit Accept / Decline controls (zero auto-load of external
//! media or link previews prior to acceptance).

use dioxus::prelude::*;
use nostrblue_core::lifecycle::{PendingMarmotWelcome, marmot_ui_port};
use nostrblue_core::stores::{profiles, social::wot_store};
use nostrblue_icons::{CheckIcon, LockIcon, ShieldIcon, SpinnerIcon, XIcon};
use nostrblue_protocol::format::truncate_pubkey;
use nostrblue_shared_ui::components::UserAvatar;
use nostrblue_ui::toast::{ToastOptions, consume_toast};

#[component]
pub fn WelcomeInviteCard(
    welcome: PendingMarmotWelcome,
    #[props(default)] on_accepted: Option<EventHandler<String>>,
) -> Element {
    let toast = consume_toast();
    let mut busy = use_signal(|| false);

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
    let inviter_pic = inviter_profile.as_ref().and_then(|p| p.picture.clone());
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
                UserAvatar {
                    picture: inviter_pic,
                    name: inviter_name.clone(),
                    class: "w-10 h-10 rounded-full shrink-0".to_string(),
                    author_pubkey: (!sender_pk.is_empty()).then(|| sender_pk.clone()),
                }
                div { class: "min-w-0 flex-1 space-y-1",
                    div { class: "flex items-center gap-1.5 flex-wrap",
                        span { class: "text-sm font-semibold text-foreground truncate", "{title}" }
                        if welcome.is_post_quantum {
                            span { class: "inline-flex items-center gap-1 px-1.5 py-0.5 rounded-full bg-emerald-500/12 text-emerald-600 dark:text-emerald-400 text-[10px] font-semibold",
                                LockIcon { class: "w-2.5 h-2.5".to_string() }
                                "PQ"
                            }
                        }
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
            div { class: "flex items-center gap-2 pt-0.5",
                button {
                    r#type: "button",
                    disabled: is_busy,
                    class: "flex-1 inline-flex items-center justify-center gap-1.5 px-3 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:opacity-90 disabled:opacity-50 transition cursor-pointer",
                    onclick: move |_| {
                        if *busy.peek() {
                            return;
                        }
                        let wid = wid_accept.clone();
                        let toast = toast;
                        busy.set(true);
                        spawn(async move {
                            let Some(port) = marmot_ui_port() else {
                                busy.set(false);
                                return;
                            };
                            match port.accept_welcome(wid).await {
                                Ok(summary) => {
                                    toast.success(
                                        format!("Joined {}", if summary.name.is_empty() { "encrypted chat" } else { &summary.name }),
                                        ToastOptions::new(),
                                    );
                                    if let Some(cb) = on_accepted {
                                        cb.call(summary.mls_group_id_hex);
                                    }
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
