//! Top frosted chrome bar for `/videos/verts`: Back button, feed/source
//! switcher dropdown (with NIP-51 Followed Hashtags), WoT pill, quick desktop
//! playback pills, and a collapsible frosted Playback Settings popover pill.

use crate::components::icons::{
    ArrowLeftIcon, CheckIcon, ChevronDownIcon, CompassIcon, FilmIcon, GlobeIcon, HashIcon,
    ListIcon, RefreshIcon, RotateCwIcon, SettingsIcon, SparklesIcon, UsersIcon, VolumeIcon,
    VolumeXIcon,
};
use crate::components::{PopoverBackdrop, WotTogglePill};
use crate::hooks::UserList;
use crate::stores::ui::settings_store::VertsPrefetchMode;
use crate::stores::video_store::{VideoCurationSet, VertsSessionSource, VIDEO_OPEN_FEED_WOT_ONLY};
use crate::utils::list_encryption::get_all_list_members;
use dioxus::prelude::*;

const PLAYBACK_SPEED_PRESETS: [(u16, &str); 6] = [
    (50, "0.5×"),
    (75, "0.75×"),
    (100, "1×"),
    (125, "1.25×"),
    (150, "1.5×"),
    (200, "2×"),
];

#[derive(Props, Clone, PartialEq)]
pub(crate) struct VertsTopChromeProps {
    pub hidden: bool,
    pub is_authenticated: bool,
    pub is_open_source: bool,
    pub supports_unseen_first: bool,
    pub wot_only: bool,
    pub unseen_first: bool,
    pub auto_advance: bool,
    pub show_top_comment: bool,
    pub prefetch_mode: VertsPrefetchMode,
    pub playback_speed_pct: u16,
    pub captions_enabled: bool,
    pub active_has_captions: bool,
    pub is_muted: bool,
    pub wake_lock_supported: bool,
    pub keep_screen_on: bool,
    pub source_snapshot: VertsSessionSource,
    pub source_menu_open: Signal<bool>,
    pub settings_menu_open: Signal<bool>,
    pub user_video_lists: Vec<VideoCurationSet>,
    pub circles: Vec<UserList>,
    pub followed_hashtags: Vec<String>,
    pub favorite_relays: Vec<String>,
    pub on_back: EventHandler<MouseEvent>,
    pub on_switch_source: EventHandler<VertsSessionSource>,
    pub on_refresh: EventHandler<()>,
    pub on_toggle_unseen_first: EventHandler<()>,
    pub on_reset_seen_history: EventHandler<()>,
    pub on_set_prefetch_mode: EventHandler<VertsPrefetchMode>,
    pub on_set_speed_pct: EventHandler<u16>,
    pub on_toggle_auto_advance: EventHandler<()>,
    pub on_toggle_top_comment: EventHandler<()>,
    pub on_toggle_captions: EventHandler<()>,
    pub on_toggle_keep_screen_on: EventHandler<()>,
    pub on_toggle_mute: EventHandler<()>,
}

#[component]
pub(crate) fn VertsTopChrome(mut props: VertsTopChromeProps) -> Element {
    let source_snapshot = props.source_snapshot.clone();
    let followed_tags = props.followed_hashtags.clone();

    rsx! {
        div {
            class: if props.hidden {
                "absolute top-0 inset-x-0 z-30 pt-safe-top bg-gradient-to-b from-black/75 via-black/35 to-transparent opacity-0 pointer-events-none transition-opacity duration-200"
            } else {
                "absolute top-0 inset-x-0 z-30 pt-safe-top bg-gradient-to-b from-black/75 via-black/35 to-transparent opacity-100 transition-opacity duration-200"
            },
            "data-verts-no-swipe": "",
            div { class: "h-[56px] px-3 sm:px-5 flex items-center justify-between gap-2",
                // Left: Back button + Feed/Context Switcher
                div { class: "flex items-center gap-2 min-w-0",
                    button {
                        r#type: "button",
                        aria_label: "Back",
                        class: "w-9 h-9 rounded-full bg-white/15 hover:bg-white/25 backdrop-blur-md flex items-center justify-center text-white transition shrink-0 cursor-pointer",
                        onclick: move |e| props.on_back.call(e),
                        ArrowLeftIcon { class: "w-5 h-5".to_string() }
                    }
                    div { class: "relative min-w-0",
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full bg-white/15 hover:bg-white/25 backdrop-blur-md text-white text-sm font-semibold transition max-w-[170px] sm:max-w-[240px] cursor-pointer",
                            aria_haspopup: "menu",
                            aria_expanded: "{props.source_menu_open}",
                            onclick: move |e| {
                                e.stop_propagation();
                                props.settings_menu_open.set(false);
                                props.source_menu_open.with_mut(|o| *o = !*o);
                            },
                            span { class: "truncate", "{source_snapshot.display_label()}" }
                            ChevronDownIcon { class: "w-4 h-4 shrink-0 opacity-80".to_string() }
                        }
                        if *props.source_menu_open.read() {
                            PopoverBackdrop {
                                on_close: move |_| props.source_menu_open.set(false),
                            }
                            div {
                                class: "absolute left-0 mt-2 w-72 max-h-[70vh] overflow-y-auto scrollbar-styled bg-zinc-950/95 text-white border border-white/15 rounded-2xl shadow-2xl backdrop-blur-xl z-50 py-1.5",
                                role: "menu",
                                onclick: move |e| e.stop_propagation(),
                                div { class: "px-3 py-1 flex items-center justify-between",
                                    span { class: "text-[11px] font-semibold uppercase tracking-wider text-white/50",
                                        "Verts Feeds"
                                    }
                                    button {
                                        r#type: "button",
                                        class: "inline-flex items-center gap-1 text-[11px] font-medium text-white/70 hover:text-white transition cursor-pointer",
                                        onclick: move |_| {
                                            props.source_menu_open.set(false);
                                            props.on_refresh.call(());
                                        },
                                        RefreshIcon { class: "w-3 h-3".to_string() }
                                        span { "Refresh" }
                                    }
                                }
                                if props.is_authenticated {
                                    VertsSourceRow {
                                        label: "Following".to_string(),
                                        selected: matches!(source_snapshot, VertsSessionSource::Following),
                                        icon: rsx! { UsersIcon { class: "w-4 h-4".to_string() } },
                                        onclick: move |_| props.on_switch_source.call(VertsSessionSource::Following),
                                    }
                                }
                                VertsSourceRow {
                                    label: "Discover".to_string(),
                                    selected: matches!(source_snapshot, VertsSessionSource::Discover),
                                    icon: rsx! { CompassIcon { class: "w-4 h-4".to_string() } },
                                    onclick: move |_| props.on_switch_source.call(VertsSessionSource::Discover),
                                }
                                if !followed_tags.is_empty() {
                                    div { class: "my-1.5 border-t border-white/10" }
                                    div { class: "px-3 py-1 text-[11px] font-semibold uppercase tracking-wider text-white/50",
                                        "Followed Hashtags"
                                    }
                                    {
                                        let all_tags = followed_tags.clone();
                                        let sel_all = matches!(
                                            &source_snapshot,
                                            VertsSessionSource::Hashtags { label, .. } if label == "Followed Hashtags"
                                        );
                                        rsx! {
                                            VertsSourceRow {
                                                label: "All Followed Hashtags".to_string(),
                                                selected: sel_all,
                                                icon: rsx! { SparklesIcon { class: "w-4 h-4".to_string() } },
                                                onclick: move |_| props.on_switch_source.call(VertsSessionSource::Hashtags {
                                                    label: "Followed Hashtags".to_string(),
                                                    tags: all_tags.clone(),
                                                }),
                                            }
                                        }
                                    }
                                    div { class: "px-3 py-1.5 flex flex-wrap gap-1.5",
                                        for tag in followed_tags.iter().take(12) {
                                            {
                                                let t = tag.clone();
                                                let is_sel = matches!(
                                                    &source_snapshot,
                                                    VertsSessionSource::Hashtag { tag: cur } if cur.eq_ignore_ascii_case(&t)
                                                );
                                                rsx! {
                                                    button {
                                                        key: "ftag-{t}",
                                                        r#type: "button",
                                                        class: if is_sel {
                                                            "inline-flex items-center gap-0.5 px-2.5 py-1 rounded-full bg-primary text-primary-foreground text-xs font-semibold cursor-pointer"
                                                        } else {
                                                            "inline-flex items-center gap-0.5 px-2.5 py-1 rounded-full bg-white/10 hover:bg-white/20 text-white/90 text-xs font-medium transition cursor-pointer"
                                                        },
                                                        onclick: move |_| props.on_switch_source.call(VertsSessionSource::Hashtag {
                                                            tag: t.clone(),
                                                        }),
                                                        HashIcon { class: "w-3 h-3 opacity-80".to_string() }
                                                        span { "{tag}" }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                                if !props.user_video_lists.is_empty() {
                                    div { class: "my-1.5 border-t border-white/10" }
                                    div { class: "px-3 py-1 text-[11px] font-semibold uppercase tracking-wider text-white/50",
                                        "Your Video Lists"
                                    }
                                    for set in props.user_video_lists.iter() {
                                        {
                                            let s = set.clone();
                                            let sel = matches!(
                                                &source_snapshot,
                                                VertsSessionSource::VideoList { naddr, .. } if naddr == &s.naddr
                                            );
                                            rsx! {
                                                VertsSourceRow {
                                                    key: "vvl-{s.naddr}",
                                                    label: s.title.clone(),
                                                    selected: sel,
                                                    icon: rsx! { FilmIcon { class: "w-4 h-4".to_string() } },
                                                    onclick: move |_| props.on_switch_source.call(VertsSessionSource::VideoList {
                                                        naddr: s.naddr.clone(),
                                                        title: s.title.clone(),
                                                        coords: s.video_coords.clone(),
                                                        event_ids: s.video_event_ids.clone(),
                                                    }),
                                                }
                                            }
                                        }
                                    }
                                }
                                if !props.circles.is_empty() {
                                    div { class: "my-1.5 border-t border-white/10" }
                                    div { class: "px-3 py-1 text-[11px] font-semibold uppercase tracking-wider text-white/50",
                                        "People Lists"
                                    }
                                    for list in props.circles.iter().take(8) {
                                        {
                                            let l = list.clone();
                                            let sel = matches!(
                                                &source_snapshot,
                                                VertsSessionSource::PeopleList { id, .. } if id == &l.id
                                            );
                                            let on_switch = props.on_switch_source;
                                            let mut menu_open = props.source_menu_open;
                                            rsx! {
                                                VertsSourceRow {
                                                    key: "vpl-{l.id}",
                                                    label: l.name.clone(),
                                                    selected: sel,
                                                    icon: rsx! { ListIcon { class: "w-4 h-4".to_string() } },
                                                    onclick: move |_| {
                                                        let list_ev = l.event.clone();
                                                        let lid = l.id.clone();
                                                        let lname = l.name.clone();
                                                        menu_open.set(false);
                                                        spawn(async move {
                                                            let members = get_all_list_members(&list_ev)
                                                                .await
                                                                .unwrap_or_default()
                                                                .into_iter()
                                                                .map(|pk| pk.to_hex())
                                                                .collect();
                                                            on_switch.call(VertsSessionSource::PeopleList {
                                                                id: lid,
                                                                name: lname,
                                                                authors: members,
                                                            });
                                                        });
                                                    },
                                                }
                                            }
                                        }
                                    }
                                }
                                if !props.favorite_relays.is_empty() {
                                    div { class: "my-1.5 border-t border-white/10" }
                                    div { class: "px-3 py-1 text-[11px] font-semibold uppercase tracking-wider text-white/50",
                                        "Favorite Relays"
                                    }
                                    for url in props.favorite_relays.iter().take(6) {
                                        {
                                            let u = url.clone();
                                            let label = url
                                                .trim_start_matches("wss://")
                                                .trim_start_matches("ws://")
                                                .trim_end_matches('/')
                                                .to_string();
                                            let sel = matches!(
                                                &source_snapshot,
                                                VertsSessionSource::Relay { url: cur, .. } if cur == &u
                                            );
                                            rsx! {
                                                VertsSourceRow {
                                                    key: "vrel-{u}",
                                                    label: label.clone(),
                                                    selected: sel,
                                                    icon: rsx! { GlobeIcon { class: "w-4 h-4".to_string() } },
                                                    onclick: move |_| props.on_switch_source.call(VertsSessionSource::Relay {
                                                        url: u.clone(),
                                                        label: label.clone(),
                                                    }),
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // Right: WoT pill (open sources), desktop quick pills, collapsible Playback Settings pill, Mute
                div { class: "flex items-center gap-1.5 shrink-0",
                    if props.is_open_source {
                        WotTogglePill {
                            active: props.wot_only,
                            compact: true,
                            extra_class: "!bg-black/45 !text-white !border-white/20 backdrop-blur-md".to_string(),
                            on_toggle: move |_| {
                                VIDEO_OPEN_FEED_WOT_ONLY.with_mut(|v| *v = !*v);
                            },
                        }
                    }
                    // Desktop quick pills (`lg+`) — folded into Playback Settings on mobile `< 1024px`
                    if props.supports_unseen_first {
                        button {
                            r#type: "button",
                            aria_pressed: props.unseen_first,
                            title: if props.unseen_first {
                                "Showing unseen shorts first (click for Newest)"
                            } else {
                                "Showing newest shorts chronologically (click for Unseen First)"
                            },
                            class: if props.unseen_first {
                                "hidden lg:inline-flex items-center gap-1 px-2.5 py-1.5 rounded-full text-xs font-semibold bg-white/20 hover:bg-white/30 text-white backdrop-blur-md transition cursor-pointer"
                            } else {
                                "hidden lg:inline-flex items-center gap-1 px-2.5 py-1.5 rounded-full text-xs font-medium bg-white/10 hover:bg-white/20 text-white/75 backdrop-blur-md transition cursor-pointer"
                            },
                            onclick: move |e| {
                                e.stop_propagation();
                                props.on_toggle_unseen_first.call(());
                            },
                            if props.unseen_first { "Unseen" } else { "Newest" }
                        }
                    }
                    button {
                        r#type: "button",
                        aria_pressed: props.auto_advance,
                        title: if props.auto_advance {
                            "Auto-advance ON (A)"
                        } else {
                            "Loop mode ON (click or press A for Auto-advance)"
                        },
                        class: if props.auto_advance {
                            "hidden lg:inline-flex px-2.5 py-1.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground transition cursor-pointer"
                        } else {
                            "hidden lg:inline-flex px-2.5 py-1.5 rounded-full text-xs font-medium bg-white/15 hover:bg-white/25 text-white/90 backdrop-blur-md transition cursor-pointer"
                        },
                        onclick: move |e| {
                            e.stop_propagation();
                            props.on_toggle_auto_advance.call(());
                        },
                        "Auto"
                    }
                    if props.active_has_captions {
                        button {
                            r#type: "button",
                            aria_pressed: props.captions_enabled,
                            title: "Toggle closed captions",
                            class: if props.captions_enabled {
                                "hidden lg:inline-flex px-2 py-1.5 rounded-full text-xs font-bold bg-white text-black transition cursor-pointer"
                            } else {
                                "hidden lg:inline-flex px-2 py-1.5 rounded-full text-xs font-semibold bg-white/15 hover:bg-white/25 text-white/90 backdrop-blur-md transition cursor-pointer"
                            },
                            onclick: move |e| {
                                e.stop_propagation();
                                props.on_toggle_captions.call(());
                            },
                            "CC"
                        }
                    }

                    // Collapsible frosted Playback Settings pill (all controls on mobile, extra settings on desktop)
                    div { class: "relative",
                        button {
                            r#type: "button",
                            aria_label: "Playback settings",
                            aria_haspopup: "menu",
                            aria_expanded: "{props.settings_menu_open}",
                            title: "Playback settings",
                            class: if *props.settings_menu_open.read() {
                                "w-9 h-9 rounded-full bg-white text-black flex items-center justify-center transition cursor-pointer"
                            } else {
                                "w-9 h-9 rounded-full bg-white/15 hover:bg-white/25 backdrop-blur-md flex items-center justify-center text-white transition cursor-pointer"
                            },
                            onclick: move |e| {
                                e.stop_propagation();
                                props.source_menu_open.set(false);
                                props.settings_menu_open.with_mut(|o| *o = !*o);
                            },
                            SettingsIcon { class: "w-4 h-4".to_string() }
                        }
                        if *props.settings_menu_open.read() {
                            PopoverBackdrop {
                                on_close: move |_| props.settings_menu_open.set(false),
                            }
                            div {
                                class: "absolute right-0 mt-2 w-72 max-h-[75vh] overflow-y-auto scrollbar-styled bg-zinc-950/95 text-white border border-white/15 rounded-2xl shadow-2xl backdrop-blur-xl z-50 p-3 space-y-3",
                                role: "menu",
                                onclick: move |e| e.stop_propagation(),
                                div { class: "text-[11px] font-semibold uppercase tracking-wider text-white/50",
                                    "Playback & Feed"
                                }
                                // Unseen First toggle
                                if props.supports_unseen_first {
                                    VertsToggleRow {
                                        label: "Unseen first".to_string(),
                                        description: "Show fresh shorts before watched ones".to_string(),
                                        enabled: props.unseen_first,
                                        on_toggle: move |_| props.on_toggle_unseen_first.call(()),
                                    }
                                }
                                // Auto-Advance toggle
                                VertsToggleRow {
                                    label: "Auto-advance".to_string(),
                                    description: "Advance to next short after playback".to_string(),
                                    enabled: props.auto_advance,
                                    on_toggle: move |_| props.on_toggle_auto_advance.call(()),
                                }
                                // Top Comment on Loop toggle
                                VertsToggleRow {
                                    label: "Top comment on loop".to_string(),
                                    description: "Surface top WoT comment after 1 loop".to_string(),
                                    enabled: props.show_top_comment,
                                    on_toggle: move |_| props.on_toggle_top_comment.call(()),
                                }
                                // Captions toggle
                                VertsToggleRow {
                                    label: "Captions (CC)".to_string(),
                                    description: "Show frosted subtitle overlay when available".to_string(),
                                    enabled: props.captions_enabled,
                                    on_toggle: move |_| props.on_toggle_captions.call(()),
                                }
                                // Wake Lock toggle (hidden on Desktop where unsupported)
                                if props.wake_lock_supported {
                                    VertsToggleRow {
                                        label: "Keep screen awake".to_string(),
                                        description: "Prevent screen dim while watching".to_string(),
                                        enabled: props.keep_screen_on,
                                        on_toggle: move |_| props.on_toggle_keep_screen_on.call(()),
                                    }
                                }

                                // Lookahead Prefetch Policy (`Auto` / `Wi-Fi` / `Off`)
                                div { class: "pt-2 border-t border-white/10 space-y-1.5",
                                    div { class: "flex items-center justify-between",
                                        span { class: "text-xs font-medium text-white/90", "Lookahead prefetch" }
                                        span { class: "text-[11px] text-white/50", "Bounded LRU" }
                                    }
                                    div { class: "grid grid-cols-3 gap-1 p-0.5 rounded-xl bg-white/10",
                                        for (mode, label) in [
                                            (VertsPrefetchMode::Auto, "Auto"),
                                            (VertsPrefetchMode::WifiOnly, "Wi-Fi"),
                                            (VertsPrefetchMode::Off, "Off"),
                                        ] {
                                            button {
                                                key: "pf-{label}",
                                                r#type: "button",
                                                class: if props.prefetch_mode == mode {
                                                    "py-1.5 rounded-lg text-xs font-semibold bg-white text-black transition cursor-pointer"
                                                } else {
                                                    "py-1.5 rounded-lg text-xs font-medium text-white/80 hover:text-white transition cursor-pointer"
                                                },
                                                onclick: move |_| props.on_set_prefetch_mode.call(mode),
                                                "{label}"
                                            }
                                        }
                                    }
                                }

                                // Playback Speed selector
                                div { class: "pt-2 border-t border-white/10 space-y-1.5",
                                    span { class: "text-xs font-medium text-white/90", "Playback speed" }
                                    div { class: "grid grid-cols-6 gap-1",
                                        for (pct, label) in PLAYBACK_SPEED_PRESETS {
                                            button {
                                                key: "spd-{pct}",
                                                r#type: "button",
                                                class: if props.playback_speed_pct == pct {
                                                    "py-1 rounded-lg text-[11px] font-semibold bg-primary text-primary-foreground transition cursor-pointer"
                                                } else {
                                                    "py-1 rounded-lg text-[11px] font-medium bg-white/10 hover:bg-white/20 text-white/85 transition cursor-pointer"
                                                },
                                                onclick: move |_| props.on_set_speed_pct.call(pct),
                                                "{label}"
                                            }
                                        }
                                    }
                                }

                                // Reset watched history
                                if props.supports_unseen_first {
                                    div { class: "pt-2 border-t border-white/10",
                                        button {
                                            r#type: "button",
                                            class: "w-full px-2.5 py-1.5 rounded-lg hover:bg-white/10 flex items-center gap-2 text-xs text-white/75 hover:text-white transition cursor-pointer",
                                            onclick: move |_| {
                                                props.settings_menu_open.set(false);
                                                props.on_reset_seen_history.call(());
                                            },
                                            RotateCwIcon { class: "w-3.5 h-3.5".to_string() }
                                            span { "Reset watched history" }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Mute button
                    button {
                        r#type: "button",
                        aria_label: if props.is_muted { "Unmute" } else { "Mute" },
                        title: if props.is_muted { "Unmute (M)" } else { "Mute (M)" },
                        class: "w-9 h-9 rounded-full bg-white/15 hover:bg-white/25 backdrop-blur-md flex items-center justify-center text-white transition cursor-pointer",
                        onclick: move |e| {
                            e.stop_propagation();
                            props.on_toggle_mute.call(());
                        },
                        if props.is_muted {
                            VolumeXIcon { class: "w-4 h-4".to_string() }
                        } else {
                            VolumeIcon { class: "w-4 h-4".to_string() }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn VertsToggleRow(
    label: String,
    description: String,
    enabled: bool,
    on_toggle: EventHandler<()>,
) -> Element {
    rsx! {
        button {
            r#type: "button",
            role: "menuitemcheckbox",
            aria_checked: enabled,
            class: "w-full flex items-center justify-between gap-3 text-left py-1 rounded-lg hover:bg-white/5 transition cursor-pointer",
            onclick: move |_| on_toggle.call(()),
            div { class: "min-w-0",
                p { class: "text-xs font-medium text-white", "{label}" }
                p { class: "text-[11px] text-white/55 truncate", "{description}" }
            }
            div {
                class: if enabled {
                    "w-9 h-5 rounded-full bg-primary p-0.5 flex items-center justify-end transition shrink-0"
                } else {
                    "w-9 h-5 rounded-full bg-white/20 p-0.5 flex items-center justify-start transition shrink-0"
                },
                div { class: "w-4 h-4 rounded-full bg-white shadow-xs" }
            }
        }
    }
}

#[component]
fn VertsSourceRow(
    label: String,
    selected: bool,
    icon: Element,
    onclick: EventHandler<MouseEvent>,
) -> Element {
    rsx! {
        button {
            r#type: "button",
            role: "menuitem",
            class: "w-full px-3 py-2 flex items-center gap-2.5 text-left hover:bg-white/10 transition cursor-pointer",
            onclick: move |e| onclick.call(e),
            span { class: "text-white/80 shrink-0", {icon} }
            span { class: "text-sm font-medium truncate flex-1", "{label}" }
            if selected {
                CheckIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
            }
        }
    }
}
