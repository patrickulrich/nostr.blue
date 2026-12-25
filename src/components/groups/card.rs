//! Redesigned NIP-29 Group Card with relay badges, subgroup indicators,
//! LiveKit AV presence badge (`kind:39004`), muted state, and `"Alice, Bob +K you follow"`
//! social proof.

use crate::components::icons::{
    GlobeIcon, LockIcon, ShieldIcon, UsersIcon, VideoIcon, VolumeXIcon,
};
use crate::routes::Route;
use crate::stores::profiles;
use crate::stores::social::group_store::{
    encode_relay_url, followed_members_in_group, get_live_presence_tracked, is_group_muted, Group,
};
use crate::utils::{is_valid_http_url, truncate_pubkey};
use dioxus::prelude::*;

fn short_relay_host(url: &str) -> String {
    url.trim_start_matches("wss://")
        .trim_start_matches("ws://")
        .trim_end_matches('/')
        .to_string()
}

#[component]
pub fn GroupCard(
    group: Group,
    /// Optional click override (used by desktop split-pane workspace).
    #[props(default)]
    on_select: Option<EventHandler<Group>>,
    /// Highlight as active when selected in the desktop split-pane.
    #[props(default = false)]
    selected: bool,
    /// Compact density for sidebar/rail layout.
    #[props(default = false)]
    compact: bool,
) -> Element {
    let encoded_relay = encode_relay_url(&group.relay_url);
    let name = group.name.clone().unwrap_or_else(|| group.id.clone());
    let valid_pic = group
        .picture
        .as_ref()
        .filter(|u| is_valid_http_url(u))
        .cloned();
    let valid_banner = group
        .banner
        .as_ref()
        .filter(|u| is_valid_http_url(u))
        .cloned();
    let nav = use_navigator();
    let group_id = group.id.clone();
    let muted = is_group_muted(&group.relay_url, &group.id);
    let live_presence = get_live_presence_tracked(&group.relay_url, &group.id);
    let live_count = live_presence
        .as_ref()
        .map(|p| p.participants.len())
        .unwrap_or(0);
    let followed = followed_members_in_group(&group.relay_url, &group.id);

    let social_proof: Option<String> = if !followed.is_empty() {
        let names: Vec<String> = followed
            .iter()
            .take(2)
            .map(|pk| {
                profiles::get_profile(pk)
                    .and_then(|m| profiles::display_name_or_name(&m))
                    .unwrap_or_else(|| truncate_pubkey(pk))
            })
            .collect();
        let extra = followed.len().saturating_sub(2);
        if extra > 0 {
            Some(format!("{} +{extra} you follow", names.join(", ")))
        } else {
            Some(format!("{} you follow", names.join(", ")))
        }
    } else {
        None
    };

    let group_for_click = group.clone();
    let card_ring = if selected {
        "border-blue-500/60 bg-blue-500/8 ring-1 ring-blue-500/30"
    } else {
        "border-border/60 bg-card hover:border-border hover:bg-accent/35"
    };
    let pad_cls = if compact { "p-3" } else { "p-4" };

    rsx! {
        div {
            class: "group rounded-2xl border overflow-hidden cursor-pointer transition {card_ring}",
            onclick: move |_| {
                if let Some(handler) = on_select {
                    handler.call(group_for_click.clone());
                } else {
                    nav.push(Route::GroupDetail {
                        encoded_relay: encoded_relay.clone(),
                        group_id: group_id.clone(),
                        invite: None,
                    });
                }
            },
            if !compact && let Some(ref banner) = valid_banner {
                div { class: "h-16 w-full bg-muted overflow-hidden",
                    img {
                        src: "{banner}",
                        class: "w-full h-full object-cover",
                        alt: "",
                        loading: "lazy",
                    }
                }
            }
            div { class: "{pad_cls} space-y-2.5",
                div { class: "flex items-center gap-3",
                    if let Some(ref pic) = valid_pic {
                        img {
                            class: if compact {
                                "w-10 h-10 rounded-xl object-cover shrink-0 bg-muted"
                            } else {
                                "w-11 h-11 rounded-2xl object-cover shrink-0 bg-muted"
                            },
                            src: "{pic}",
                            alt: "{name}",
                            loading: "lazy",
                        }
                    } else {
                        div {
                            class: if compact {
                                "w-10 h-10 rounded-xl bg-indigo-500/12 text-indigo-600 dark:text-indigo-400 flex items-center justify-center shrink-0"
                            } else {
                                "w-11 h-11 rounded-2xl bg-indigo-500/12 text-indigo-600 dark:text-indigo-400 flex items-center justify-center shrink-0"
                            },
                            UsersIcon { class: "w-5 h-5".to_string() }
                        }
                    }

                    div { class: "flex-1 min-w-0",
                        div { class: "flex items-center gap-1.5 min-w-0",
                            h3 { class: "font-semibold text-sm text-foreground group-hover:text-blue-600 dark:group-hover:text-blue-400 transition truncate",
                                "{name}"
                            }
                            if muted {
                                VolumeXIcon { class: "w-3.5 h-3.5 text-muted-foreground shrink-0".to_string() }
                            }
                            if group.is_private {
                                LockIcon { class: "w-3.5 h-3.5 text-amber-500 shrink-0".to_string() }
                            }
                        }
                        if let Some(ref about) = group.about {
                            p { class: "text-xs text-muted-foreground line-clamp-1 mt-0.5",
                                "{about}"
                            }
                        } else {
                            p { class: "text-[11px] text-muted-foreground/80 truncate mt-0.5 flex items-center gap-1",
                                GlobeIcon { class: "w-3 h-3 shrink-0".to_string() }
                                span { class: "truncate", "{short_relay_host(&group.relay_url)}" }
                            }
                        }
                    }
                }

                // Metadata badges row
                div { class: "flex items-center gap-1.5 flex-wrap",
                    if live_count > 0 || group.has_livekit {
                        span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 text-[11px] font-medium",
                            VideoIcon { class: "w-3 h-3".to_string() }
                            if live_count > 0 {
                                "{live_count} in AV"
                            } else {
                                "AV Room"
                            }
                        }
                    }
                    if group.is_private {
                        span { class: "px-2 py-0.5 rounded-full bg-amber-500/12 text-amber-600 dark:text-amber-400 text-[11px] font-medium",
                            "Private"
                        }
                    }
                    if group.is_closed {
                        span { class: "px-2 py-0.5 rounded-full bg-rose-500/12 text-rose-600 dark:text-rose-400 text-[11px] font-medium",
                            "Invite Only"
                        }
                    }
                    if group.is_restricted {
                        span { class: "px-2 py-0.5 rounded-full bg-orange-500/12 text-orange-600 dark:text-orange-400 text-[11px] font-medium",
                            "Members Write"
                        }
                    }
                    if !group.child_ids.is_empty() {
                        span { class: "px-2 py-0.5 rounded-full bg-blue-500/12 text-blue-600 dark:text-blue-400 text-[11px] font-medium",
                            if group.child_ids.len() == 1 {
                                "1 subgroup"
                            } else {
                                "{group.child_ids.len()} subgroups"
                            }
                        }
                    }
                    if group.relay_verified {
                        span {
                            class: "inline-flex items-center gap-0.5 text-[11px] text-emerald-600 dark:text-emerald-400",
                            title: "Relay signing key verified via NIP-11",
                            ShieldIcon { class: "w-3 h-3".to_string() }
                        }
                    }
                }

                // Social proof row
                if let Some(ref proof) = social_proof {
                    p { class: "text-[11px] text-muted-foreground truncate pt-1 border-t border-border/50",
                        "{proof}"
                    }
                }
            }
        }
    }
}

#[component]
pub fn GroupCardSkeleton() -> Element {
    rsx! {
        div { class: "bg-card border border-border/60 rounded-2xl p-4 animate-pulse space-y-3",
            div { class: "flex items-center gap-3",
                div { class: "w-11 h-11 rounded-2xl bg-muted shrink-0" }
                div { class: "flex-1 space-y-2",
                    div { class: "h-4 bg-muted rounded w-1/2" }
                    div { class: "h-3 bg-muted/70 rounded w-3/4" }
                }
            }
        }
    }
}
